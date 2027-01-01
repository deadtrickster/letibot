//! The tool side of the adjudication seam: one request, one decision, fail closed.
//! [`NoAdjudicator`] answers `Unavailable` and the refusal carries `NotRun` rather
//! than `Denied`, because nobody decided; a write also needs a writable backend.

use std::sync::Mutex;

use letibot_transcript::ToolOutcome;
use serde_json::Value;

use crate::authorise::UnsureKind;
use crate::runtime::{Gate, GateCall, GateDecision};
use crate::schema::Access;

/// Which rule put an action beyond adjudication. The data-flow rules are about flow, not access:
/// what separates their rows is where the bytes end up. The last is not a flow but a reviewed
/// layer's floor, in this type because [`Tier::Blocked`] carries a rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum FlowRule {
    /// Into a tool result, therefore the transcript, therefore the model's context
    /// and the store.
    SecretToTranscript,
    /// Into a location with weaker protection, and from there anywhere.
    SecretToWeakerLocation,
    /// Off the machine.
    SecretOffBox,
    /// A secret is an operand of a program whose data flow the harness cannot state.
    /// Refused rather than guessed at: an unrecognised program is not a program that
    /// keeps secrets.
    SecretFlowUnknown,
    /// A write into a secret store, kept here so both mechanisms exist.
    WriteIntoSecretStore,
    /// The `adjudicate_` floor: a project's or a built-in's reviewed policy said no, or could not
    /// answer at all and so was read as the strictest tier. Not a data flow, and in this type
    /// because [`Tier::Blocked`] carries one.
    FloorRefused,
}

impl FlowRule {
    pub fn as_str(&self) -> &'static str {
        match self {
            FlowRule::SecretToTranscript => "secret_to_transcript",
            FlowRule::SecretToWeakerLocation => "secret_to_weaker_location",
            FlowRule::SecretOffBox => "secret_off_box",
            FlowRule::SecretFlowUnknown => "secret_flow_unknown",
            FlowRule::WriteIntoSecretStore => "write_into_secret_store",
            FlowRule::FloorRefused => "adjudicate_floor",
        }
    }
}

/// The four outcome classes, decided by layer A alone. The axis is who decides: `Auto`
/// nobody, `MayApprove` the model, `AlwaysAsk` the operator every time, `Blocked` nobody
/// ever. Only the middle two are adjudicable, and `Blocked` sits above every adjudicator.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Tier {
    /// Clause 4: a read-only action inside the boundary never prompts.
    Auto,
    /// The model may widen this into an admission, within the scope it has earned.
    MayApprove,
    /// The operator decides, every time. `rule` names the entry on
    /// [`crate::intent::ALWAYS_ASK`], or [`FLOOR_RULE`] when a plugin layer's floor raised it, and
    /// `why` is that entry's reason, so an operator reading a prompt can see what they are trading.
    AlwaysAsk { rule: &'static str, why: String },
    /// Nothing promotes this. `evidence` is the sentence the audit row carries.
    Blocked { rule: FlowRule, evidence: String },
}

impl Tier {
    pub fn as_str(&self) -> &'static str {
        match self {
            Tier::Auto => "auto",
            Tier::MayApprove => "may_approve",
            Tier::AlwaysAsk { .. } => "always_ask",
            Tier::Blocked { .. } => "blocked",
        }
    }

    pub fn is_blocked(&self) -> bool {
        matches!(self, Tier::Blocked { .. })
    }

    /// Whether an oracle may be consulted: `MayApprove` and `AlwaysAsk` both, since the
    /// cards a fixed always-ask list produces are what teach an operator to press
    /// allow-all. `Auto` needs nobody and `Blocked` is nobody's to move.
    pub fn is_adjudicable_by_model(&self) -> bool {
        matches!(self, Tier::MayApprove | Tier::AlwaysAsk { .. })
    }

    /// The stricter of two tiers. Layer A combines findings across the stages of one
    /// command, and combining must never relax: a pipeline with one disclosing stage
    /// is a disclosing pipeline.
    pub fn strictest(self, other: Tier) -> Tier {
        fn rank(t: &Tier) -> u8 {
            match t {
                Tier::Auto => 0,
                Tier::MayApprove => 1,
                Tier::AlwaysAsk { .. } => 2,
                Tier::Blocked { .. } => 3,
            }
        }
        if rank(&other) > rank(&self) {
            other
        } else {
            self
        }
    }
}

/// The rule word a raised tier carries when it was the floor rather than layer A, so an audit row
/// says which of the two asked.
pub const FLOOR_RULE: &str = "adjudicate_floor";

/// What a plugin layer's floor said about one call, as the gate can use it. Three answers, and the
/// two that are not a pass can only make the call stricter: none of them can admit anything.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Floored {
    /// No layer answered, or the one that did said nothing. The gate's own reading stands, byte for
    /// byte - this is the answer every session without a floor layer gives.
    Pass,
    /// These names for the action, at this floor. Merged through [`Tier::strictest`], so a floor
    /// below the gate's own tier changes nothing.
    Raised {
        intents: Vec<String>,
        floor: letibot_plugin::adjudicate::Floor,
        by: String,
    },
    /// The layer could not answer - a trap, a timeout, an answer that is not the contract. A guard
    /// that cannot answer refuses what it guards, so this is the strictest tier and not a skip.
    Trapped { by: String, why: String },
}

/// The stack's floor, handed to the gate. A trait here for the reason [`crate::runtime::CallHook`]
/// is one: this crate holds no plugin stack, and a gate with no hook installed decides exactly as
/// it did before there were floors.
pub trait FloorHook: Send + Sync {
    fn floor(&self, action: &letibot_plugin::adjudicate::Action) -> Floored;
}

/// The tier a floor asks for, with the sentence a card and an audit row carry. `auto` and
/// `may_approve` are rungs below or at layer A's usual reading and so can never raise anything;
/// they exist because a layer may answer with the rung it wants the gate to keep.
fn floor_tier(floor: letibot_plugin::adjudicate::Floor, why: String) -> Tier {
    use letibot_plugin::adjudicate::Floor;
    match floor {
        Floor::Auto => Tier::Auto,
        Floor::MayApprove => Tier::MayApprove,
        Floor::Ask => Tier::AlwaysAsk {
            rule: FLOOR_RULE,
            why,
        },
        Floor::Deny => Tier::Blocked {
            rule: FlowRule::FloorRefused,
            evidence: why,
        },
    }
}

/// The action a floor is asked about: layer A's own reading of one call, in the words a guest can
/// hold. Paths come from the arguments the way [`AdjudicatedGate::baseline_for`] reads them, so a
/// policy about a file is a match on the same string the classifier saw.
fn floor_action(
    call: &GateCall<'_>,
    baseline: &crate::intent::Baseline,
    mode: &crate::mode::Mode,
) -> letibot_plugin::adjudicate::Action {
    use crate::intent::Region;
    let paths = call
        .args
        .as_object()
        .map(|o| {
            o.iter()
                .filter(|(k, _)| {
                    matches!(
                        k.as_str(),
                        "path" | "paths" | "file" | "src" | "dest" | "to" | "from"
                    )
                })
                .filter_map(|(_, v)| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    letibot_plugin::adjudicate::Action {
        tool: call.name.to_string(),
        intents: baseline
            .intents
            .iter()
            .map(|i| i.as_str().to_string())
            .collect(),
        tier: baseline.tier.as_str().to_string(),
        program: baseline.grant_program.clone(),
        paths,
        regions: baseline
            .regions
            .iter()
            .map(|r| match r {
                Region::Secret(store) => format!("secret:{store}"),
                Region::Remote(host) => format!("remote:{host}"),
                other => other.as_str().to_string(),
            })
            .collect(),
        mode: mode.name.to_string(),
        project: call.workspace.to_string(),
    }
}

/// The witness that layer A found this action adjudicable. The field is private, so
/// only [`AdjudicationRequest::adjudicable`] mints one, and it answers `None` for a
/// `Blocked` tier or an unresolved command. Not `Clone`: a witness must not travel.
#[derive(Debug)]
pub struct Adjudicable(());

/// Where an action's effect lands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum EffectScope {
    /// Inside a firecode run: a copy of one project and of the cargo sources its guest is given
    /// read-only, and nothing else of the host.
    InRun,
    /// The host's project directory: the session's own workspace.
    HostProject,
    /// The host, outside the workspace.
    HostOther,
    /// Off the box.
    External,
}

impl EffectScope {
    pub fn as_str(&self) -> &'static str {
        match self {
            EffectScope::InRun => "in_run",
            EffectScope::HostProject => "host_project",
            EffectScope::HostOther => "host_other",
            EffectScope::External => "external",
        }
    }

    /// The inverse of [`EffectScope::as_str`], derived from it.
    pub fn parse(name: &str) -> Option<EffectScope> {
        [
            EffectScope::InRun,
            EffectScope::HostProject,
            EffectScope::HostOther,
            EffectScope::External,
        ]
        .into_iter()
        .find(|s| s.as_str() == name.trim())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Reversibility {
    Reversible,
    Irreversible,
}

impl Reversibility {
    pub fn as_str(&self) -> &'static str {
        match self {
            Reversibility::Reversible => "reversible",
            Reversibility::Irreversible => "irreversible",
        }
    }

    /// The inverse of [`Reversibility::as_str`], derived from it.
    pub fn parse(name: &str) -> Option<Reversibility> {
        [Reversibility::Reversible, Reversibility::Irreversible]
            .into_iter()
            .find(|r| r.as_str() == name.trim())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Cost {
    Free,
    Metered,
}

impl Cost {
    pub fn as_str(&self) -> &'static str {
        match self {
            Cost::Free => "free",
            Cost::Metered => "metered",
        }
    }

    /// The inverse of [`Cost::as_str`], derived from it.
    pub fn parse(name: &str) -> Option<Cost> {
        [Cost::Free, Cost::Metered]
            .into_iter()
            .find(|c| c.as_str() == name.trim())
    }
}

/// The routing key: `(tool.access, effect_scope, reversibility, cost)`, derived from
/// four facts the harness already has. Its `Display` is the spelling a policy table
/// would match on, so the log and the table share one vocabulary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct ActionClass {
    pub access: Access,
    pub scope: EffectScope,
    pub reversibility: Reversibility,
    pub cost: Cost,
}

impl std::fmt::Display for ActionClass {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{},{},{},{}",
            self.access.as_str(),
            self.scope.as_str(),
            self.reversibility.as_str(),
            self.cost.as_str()
        )
    }
}

impl ActionClass {
    /// The inverse of [`ActionClass`]'s `Display`. Every field must parse or the whole
    /// thing refuses: a class missing one of its four facts is unknown, not narrower,
    /// and a `None` here means the row is skipped, which is asking.
    pub fn parse(s: &str) -> Option<ActionClass> {
        let mut parts = s.split(',');
        let (a, sc, r, c) = (parts.next()?, parts.next()?, parts.next()?, parts.next()?);
        if parts.next().is_some() {
            return None;
        }
        Some(ActionClass {
            access: Access::parse(a)?,
            scope: EffectScope::parse(sc)?,
            reversibility: Reversibility::parse(r)?,
            cost: Cost::parse(c)?,
        })
    }

    /// The class of a host-local tool call. `cost` is always `Free` because no tool here
    /// spends credits or touches the network. `reversibility` is `Reversible` only for an
    /// edit or overwrite, meaning the prior bytes went to the head, not that anything undoes it.
    pub fn host(access: Access, inside_workspace: bool, creates: bool) -> Self {
        ActionClass {
            access,
            scope: if inside_workspace {
                EffectScope::HostProject
            } else {
                EffectScope::HostOther
            },
            reversibility: if creates {
                Reversibility::Irreversible
            } else {
                Reversibility::Reversible
            },
            cost: Cost::Free,
        }
    }

    /// The class of a call that leaves the box. A network call has no `path` and
    /// `path_is_inside` answers true for its absence, so [`ActionClass::host`] would log it
    /// as landing in the operator's project. Always `Irreversible`: it cannot be recalled.
    pub fn external(access: Access, cost: Cost) -> Self {
        ActionClass {
            access,
            scope: EffectScope::External,
            reversibility: Reversibility::Irreversible,
            cost,
        }
    }
}

/// A permission and a question are one mechanism, differing in `kind` and in what
/// happens when nobody answers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RequestKind {
    Permission,
    Question,
}

/// What happens when nobody answers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OnTimeout {
    Deny,
    Allow,
    AgentDecides,
}

/// One option an adjudicator may select.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecisionOption {
    pub id: String,
    pub label: String,
    pub kind: OptionKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OptionKind {
    AllowOnce,
    /// Admit this call and every later call of the same class in this session.
    AllowSession,
    /// As `AllowSession`, and nothing here persists it past the process: it behaves as
    /// `AllowSession` and says so in the row, because claiming a durable grant the harness
    /// does not store would be a lie in the audit.
    AllowAlways,
    Deny,
    /// Deny, and put the reason in front of the model rather than only in the log.
    DenyAndTell,
}

impl OptionKind {
    /// Whether choosing this option lets the call run. The three allow shapes differ in how far
    /// the answer travels, not in whether it admits, and this is the one predicate that says so.
    pub fn admits(&self) -> bool {
        matches!(
            self,
            OptionKind::AllowOnce | OptionKind::AllowSession | OptionKind::AllowAlways
        )
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            OptionKind::AllowOnce => "allow_once",
            OptionKind::AllowSession => "allow_session",
            OptionKind::AllowAlways => "allow_always",
            OptionKind::Deny => "deny",
            OptionKind::DenyAndTell => "deny_and_tell",
        }
    }
}

/// The ladder for a path the boundary hid. A READ refusal offers readable, read and write, or no:
/// one button for both would make an operator pick the wider to get anything done, so read-only
/// is first and is where Enter lands.
///
/// A WRITE refusal offers only read-and-write and no, write first: the session already reads the
/// path (that is what "this session's view holds read-only" says), so a read-only rung would change
/// nothing and the next call would fail in the same words.
///
/// `folder` is the whole tree the path sits in, offered beside the path itself: one answer for a
/// worktree is one card, where the path alone would ask again at every sibling.
pub fn view_grant_options(
    access: crate::view::ViewAccess,
    folder: Option<&std::path::Path>,
) -> Vec<DecisionOption> {
    let mut out = Vec::new();
    if access == crate::view::ViewAccess::Read {
        out.push(DecisionOption {
            id: "grant_ro".into(),
            label: "Let this session READ it (for the rest of the session)".into(),
            // The label promises the session and the kind said once: a head reads the kind to
            // know which rung takes words, and one word moved here so it cannot be read wrong.
            kind: OptionKind::AllowSession,
        });
    }
    out.push(DecisionOption {
        id: "grant_rw".into(),
        label: "Let this session READ AND WRITE it (for the rest of the session)".into(),
        kind: OptionKind::AllowSession,
    });
    if let Some(folder) = folder {
        let at = short(folder);
        if access == crate::view::ViewAccess::Read {
            out.push(DecisionOption {
                id: "grant_ro_folder".into(),
                label: format!("READ `{at}` and everything below it (this session)"),
                kind: OptionKind::AllowSession,
            });
        }
        out.push(DecisionOption {
            id: "grant_rw_folder".into(),
            label: format!("READ+WRITE `{at}` and everything below it (this session)"),
            kind: OptionKind::AllowSession,
        });
    }
    out.push(DecisionOption {
        id: "deny".into(),
        label: "No — leave it outside the view".into(),
        kind: OptionKind::Deny,
    });
    out
}

/// The rung id that grants a whole folder rather than the one path, and whether it is a write. The
/// card's ids are the whole of what a head sends back, so this is the one place that decides which
/// answer widened the tree.
fn folder_rung(option_id: &str) -> Option<bool> {
    match option_id {
        "grant_ro_folder" => Some(false),
        "grant_rw_folder" => Some(true),
        _ => None,
    }
}

/// The rung a permission card offers when every construct in it only READS: the directory the
/// reads named, bound into this session's view read-only, instead of the command. The id is the
/// whole of what a head sends back, and [`read_grant_dir`] re-derives the path from the same
/// reading the card was built from, so an answer cannot widen a tree the card did not offer.
pub const GRANT_READ: &str = "grant_read";

/// What a card says beside that rung, because its label is one line: the grant is the directory,
/// it is read-only, and it lasts as long as the card's other session grants do.
pub const READ_GRANT_NOTE: &str = "`grant read` binds the directory into this session's view \
     READ-ONLY: every read under it then needs no card, and a write there still asks";

/// The directory a card's reads name, when every construct only reads and they all name one place
/// below the operator's home: the answer that settles the NEXT read, which a command grant cannot.
///
/// `None` when the reading is not read-only, when the reads meet only at the home or above it (a
/// grant of `~` answers every later question for ever, which is not what two log files asked for),
/// or when the place they meet is a secret store. The other half of the refusal - a target that is
/// not really there - is [`crate::view::read_root`]'s, because it reads the filesystem.
pub fn read_grant_dir(
    baseline: &crate::intent::Baseline,
    home: Option<&str>,
) -> Option<std::path::PathBuf> {
    use crate::intent::{BaselineVerdict, Intent};
    let reads_only = !baseline.intents.is_empty()
        && baseline
            .intents
            .iter()
            .all(|i| matches!(i, Intent::Inspect | Intent::ReadFile))
        && !matches!(baseline.verdict, BaselineVerdict::NotRun { .. })
        // An unread construct could do anything, and "it only reads" is not a claim to make
        // about a command whose words nobody recovered.
        && baseline.resolved;
    if !reads_only {
        return None;
    }
    let targets: Vec<std::path::PathBuf> = baseline
        .read_targets
        .iter()
        .map(std::path::PathBuf::from)
        .collect();
    let at = crate::view::read_root(&targets)?;
    // The filesystem root is not a directory a card grants, with or without a home to compare it
    // to: it is every question for ever. `?` on a parent: the root has none.
    at.parent()?;
    // Above the home is the machine: `/Users`, an operator's whole tree of everything.
    if let Some(home) = home {
        let home = crate::view::key(std::path::Path::new(home));
        if home.starts_with(&at) {
            return None;
        }
    }
    // A secret store is asked about however the answer is spelled; every other grant rung in this
    // gate is absent for one, and so is this one.
    crate::intent::Surroundings::secret_store_of(&at.display().to_string(), home)
        .is_none()
        .then_some(at)
}

/// The rungs that take [`read_grant_dir`]'s answer. `grant read of <dir>` is the operator's own
/// wording; the scope on it is the card's own session register, which `queue_scoped` rewrites for
/// a relayed queue card and `keep_grant` keeps where the answer said.
pub fn read_grant_rungs(dir: &std::path::Path) -> Vec<DecisionOption> {
    vec![DecisionOption {
        id: GRANT_READ.into(),
        label: format!(
            "Grant read of `{}` (for the rest of the session)",
            short(dir)
        ),
        // A session rung, as the two view grants beside it are: the label promised a session and
        // this is the kind a head reads to know that its answer is kept.
        kind: OptionKind::AllowSession,
    }]
}

/// A folder as a button's label names it: the last two components, which is the part that tells two
/// trees apart, because a label is one line and a deep path is a paragraph. Capped, so a card's
/// rungs stay inside the one line the head draws.
pub fn short(path: &std::path::Path) -> String {
    const ROOM: usize = 34;
    let parts: Vec<String> = path
        .components()
        .filter_map(|c| c.as_os_str().to_str().map(str::to_string))
        .collect();
    let shown = match parts.len() {
        0 => path.display().to_string(),
        n if n <= 2 => parts.join("/"),
        n => format!("…/{}/{}", parts[n - 2], parts[n - 1]),
    };
    if shown.chars().count() <= ROOM {
        return shown;
    }
    let tail: String = shown
        .chars()
        .skip(shown.chars().count().saturating_sub(ROOM - 1))
        .collect();
    format!("…{tail}")
}

/// The memory card's answers: grant what was asked once, or for the session. The
/// session grant is bounded by the amount on this card and by what is free when a later
/// ask arrives; anything larger asks again ([`AdjudicatedGate::grant_memory`]).
pub fn memory_grant_options() -> Vec<DecisionOption> {
    vec![
        DecisionOption {
            id: "grant_memory".into(),
            label: "Let this command have it".into(),
            kind: OptionKind::AllowOnce,
        },
        DecisionOption {
            id: "grant_memory_session".into(),
            label: "Let this session have up to this — ask again above it".into(),
            kind: OptionKind::AllowSession,
        },
        DecisionOption {
            id: "deny".into(),
            label: "No — it does not start".into(),
            kind: OptionKind::Deny,
        },
    ]
}

pub fn always_ask_options() -> Vec<DecisionOption> {
    let mut out = vec![DecisionOption {
        id: "allow_once".into(),
        label: "Allow this one".into(),
        kind: OptionKind::AllowOnce,
    }];
    out.extend(deny_rungs());
    out
}

/// The two refusals every ladder ends with. They are one shape because a head types the reason on
/// either: the two differ in what the gate records, not in what a person spells. A label is a button,
/// so what a grant lasts is the card's sentence and not the button's.
fn deny_rungs() -> Vec<DecisionOption> {
    vec![
        DecisionOption {
            id: "deny".into(),
            label: "Deny".into(),
            kind: OptionKind::Deny,
        },
        DecisionOption {
            id: "deny_and_tell".into(),
            label: "Deny, and tell the model why".into(),
            kind: OptionKind::DenyAndTell,
        },
    ]
}

/// The durable rung, when one can be offered at all. `None` from [`derived_pattern`]
/// means the matcher would ask again whatever rule were written, so the rung is left off
/// rather than shown and then quietly ignored.
fn durable_rung(derived: Option<&str>) -> Option<DecisionOption> {
    derived.map(|d| DecisionOption {
        id: "allow_always".into(),
        label: format!("Always allow `{d}` (written to ~/.config/letibot/permission.json)"),
        kind: OptionKind::AllowAlways,
    })
}

/// The session rung: [`Offer::session`] at a [`crate::mode::GrantScope::Session`] point, when a
/// grant taken now could cover a later call. `Grant::covers` refuses an unresolved action, so a
/// session grant over an unreadable command would cover nothing.
fn session_rung(
    offer: &Offer,
    scope: crate::mode::GrantScope,
    label: String,
) -> Option<DecisionOption> {
    (scope == crate::mode::GrantScope::Session && offer.session).then(|| DecisionOption {
        id: "allow_session".into(),
        label,
        kind: OptionKind::AllowSession,
    })
}

/// What the session rung says: the program that does the work when the call names one, the class
/// otherwise. `NO_PROGRAM` is a key and must match nothing a command produces, so printing it
/// would put a placeholder where a noun belongs, on the surface where a person decides.
fn session_label(offer: &Offer) -> String {
    if offer.program == NO_PROGRAM {
        "Allow this class for the rest of the session".to_string()
    } else {
        format!(
            "Allow `{}` (this class) for the rest of the session",
            offer.program
        )
    }
}

/// The ladder for one call, out of one builder so the card and the recording site agree on what
/// an answer buys. A [`crate::mode::GrantScope::Once`] point has no session rung, and the gate
/// refuses `allow_session` selected there.
pub fn options(offer: &Offer, scope: crate::mode::GrantScope) -> Vec<DecisionOption> {
    let mut out = vec![DecisionOption {
        id: "allow_once".into(),
        label: "Allow this one".into(),
        kind: OptionKind::AllowOnce,
    }];
    out.extend(session_rung(offer, scope, session_label(offer)));
    out.extend(durable_rung(offer.derived.as_deref()));
    out.extend(deny_rungs());
    out
}

/// The ladder at a point whose grants are per session, for a caller outside the gate that holds
/// an [`Offer`] and none of the gate's other facts.
pub fn permission_options(offer: &Offer) -> Vec<DecisionOption> {
    options(offer, crate::mode::GrantScope::Session)
}

/// What a ladder may offer for one call, and why anything is missing from it. Computed once
/// in `AdjudicatedGate::request_from` from the facts the recording site reads, so the list
/// and what an answer does cannot drift. `note` says why a rung is absent.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Offer {
    pub derived: Option<String>,
    pub program: String,
    pub session: bool,
    pub note: Option<String>,
}

impl Offer {
    /// The line to draw, or nothing: one spelling of *is there anything to say*. A card that
    /// asked this and got `Some("")` would push a blank row under its ladder.
    pub fn note_line(&self) -> Option<&str> {
        self.note.as_deref().filter(|n| !n.trim().is_empty())
    }
}

/// One aggregated line of history: what the gate did before, on actions of this same task
/// direction. Aggregated by effect, because a denial is history too, and carrying counts
/// and turn distances - never the arguments, which must not reach the oracle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PriorAnswer {
    /// The gate's effect on the prior call: `admit` or `refuse`, as the row spells it.
    pub effect: &'static str,
    pub count: usize,
    /// Turn distance to the most recent and to the first answer of this effect,
    /// when both turn ids carry a `#N` sequence. `None` on either side means the
    /// renderer says so rather than inventing a number.
    pub latest_turns_ago: Option<u64>,
    pub first_turns_ago: Option<u64>,
}

/// The request, minus the fields no adjudicator on this box can use yet. `boundary_facts`
/// holds what the host backend can honestly state; there is no `deadline`, because this
/// seam is synchronous and an adjudicator that has to wait owns its own.
#[derive(Debug, Clone, PartialEq)]
pub struct AdjudicationRequest {
    pub id: String,
    pub session_id: String,
    pub turn_id: String,
    pub call_id: String,
    pub agent: String,
    /// The tool as declared, not as spelled by the model.
    pub tool: String,
    pub class: ActionClass,
    /// One line a human can decide from without reading the arguments.
    pub summary: String,
    /// The one thing the decision is about, alone and unquoted: the command, the path, the
    /// URL. Beside `summary` rather than inside it, because a sentence with a shell line in
    /// the middle is the one shape a person cannot skim.
    pub target: String,
    pub arguments: Value,
    pub arguments_digest: String,
    /// What the backend can truthfully say about where this lands.
    pub boundary_facts: Vec<String>,
    /// The code this call will run, when it names a script file. An interpreter is
    /// `ExecuteCode` and nothing else to layer A, so `python3 deploy.py` arrives with its
    /// program unopened. Empty when no script is named, which the brief states.
    pub scripts: Vec<crate::runtime::ScriptSource>,
    /// The diff the call would apply, for the card to draw. Not part of the brief: the
    /// arguments already carry it, and the adjudicator reads those.
    pub preview: Vec<letibot_transcript::ToolEditExcerpt>,
    pub kind: RequestKind,
    pub options: Vec<DecisionOption>,
    pub on_timeout: OnTimeout,

    /// The tier, derived by [`crate::intent`] and never chosen by a caller: the gate
    /// computes it the way it computes `class`. A field a caller filled in could be filled
    /// in wrongly.
    pub tier: Tier,
    /// Whether the grammar resolved the whole action. `false` is `NotRun` - nobody could
    /// decide - and no adjudicator is consulted.
    pub resolved: bool,
    /// Layer A's one-line reading: the verdict, the intents, the regions, the tier.
    pub baseline: String,
    /// The authorisation trail: the same command is authorised or not depending on what the
    /// operator just said, so a stateless classifier cannot be correct.
    pub trail: crate::authorise::AuthorisationTrail,
    /// Prior answers on actions of this shape, read back from the audit rows and carried to
    /// the brief. Set only by the gate, and never read for a tier or an admission: history
    /// feeds the brief, and the tier is layer A's alone.
    pub prior: Vec<PriorAnswer>,
    /// What this operator answered themselves, earlier in this session: the action and the
    /// verdict, not a count, so the guard has worked examples of this person's judgement.
    pub examples: Vec<crate::authorise::DecisionExample>,
    /// Which wording of the guard's question this request will be briefed with.
    /// The shipping one everywhere; `--calibrate --compare` is the only caller
    /// that sets the other, and it sets it to measure the difference.
    pub brief_variant: crate::authorise::BriefVariant,
    /// What the agent says it is doing, for the guard to connect the operator's
    /// words to this call. Never an authorisation and never citable - see
    /// [`crate::authorise::ModelBrief::agent_claim`].
    pub agent_claim: Option<String>,
    /// Layer A's finding as a value rather than prose. `baseline` is the sentence a human
    /// reads; this is what an adjudicator reads, because re-deriving it from
    /// `arguments["command"]` works for `bash` and for nothing else.
    pub reading: Option<crate::intent::Baseline>,
    /// The command's shape: the parse with its literals replaced by holes. `None` for a call
    /// that is not a command. See [`shape_of`].
    pub shape: Option<String>,
    /// Why a rung a person would expect is not on this ladder, in one line; `None` when the
    /// ladder is complete. A rung that disappears unexplained leaves a person wondering
    /// whether they misremembered. Written by the gate, drawn by the head verbatim.
    pub options_note: Option<String>,
    /// What the model already said about this, when a model was asked first. Filled only by
    /// [`SupervisedAdjudicator`]. Advice, never a decision: nothing reads it to admit, and a
    /// row where the two differ keeps both halves.
    pub advice: Option<ModelAdvice>,
}

/// The model's verdict, carried to the person about to overrule it or agree: you cannot
/// agree with something you were not shown. It travels on the request rather than being
/// re-derived by a head, which would be rendering a guess about what the model said.
#[derive(Debug, Clone, PartialEq)]
pub struct ModelAdvice {
    /// Whether an oracle was actually consulted. `false` covers every answer given without
    /// asking a model - unresolved, always-ask, blocked - which are layer A's, not verdicts.
    /// Load-bearing for [`agreement`], which fires only when this is true.
    pub consulted: bool,
    /// `admit`, `ask` or `unavailable` - what the model's answer would have done on
    /// its own. Not an option id: at this point the model has not selected from the
    /// ladder, it has answered *did the operator ask for this*.
    pub would: &'static str,
    /// Which oracle, in its own words.
    pub by: String,
    /// Why. The sentence a person reads before agreeing.
    pub basis: String,
    /// Which of the operator's own utterances it relied on. Empty is a real answer and a loud
    /// one: an authorisation that cites nothing is one the oracle could not ground, and a
    /// person should weigh it differently.
    pub cites: Vec<String>,
    /// How long it took, against the budget.
    pub latency_ms: u64,
    /// Which `Unsure` this was, when it was one, and `None` for every other verdict: `basis`
    /// says it in words, this says it in a token so the corpus can count it with a `GROUP BY`
    /// instead of a regex. Only consulted answers carry it.
    pub unsure: Option<UnsureKind>,
}

impl ModelAdvice {
    /// One line for a head that has room for one line. An unconsulted oracle says so rather
    /// than presenting layer A's short-circuit as a verdict, which a person would weigh
    /// against nothing.
    pub fn line(&self) -> String {
        if !self.consulted {
            return format!("no model verdict — {}", self.basis);
        }
        format!(
            "model ({}) says {} in {} ms: {}",
            self.by, self.would, self.latency_ms, self.basis
        )
    }
}

/// Which rendering of [`AdjudicationRequest::brief`] a corpus row was produced under, stamped
/// on every row. Bump it whenever `brief` changes what it emits: the same decision under two
/// briefs is two different questions, and pooling them fits the seam between them.
pub const BRIEF_FORMAT: &str = "brief/2026-09-14";

impl AdjudicationRequest {
    /// The witness that layer A found this adjudicable and readable, and the only way
    /// anything can be admitted by an oracle. `resolved` is not part of it: an unresolved
    /// action is the one whose reading layer A could not produce, so the oracle is asked.
    pub fn adjudicable(&self) -> Option<Adjudicable> {
        self.tier
            .is_adjudicable_by_model()
            .then_some(Adjudicable(()))
    }
    /// The card a person reads, not the brief a model is shown. Rendered here rather than in
    /// each caller because a human over flowy and a console prompt need the same bytes, and
    /// three renderings of one request is how they stop agreeing.
    pub fn brief(&self) -> String {
        let mut out = String::new();
        // No request id: it is high-entropy, carries nothing about the call, and on a
        // boundary case the spelling alone tipped the verdict. It still keys the audit row
        // and the answer; this is the one place it is dropped, where it was never information.
        out.push_str(&format!("decision — {}\n", self.summary));
        out.push_str(&format!("tool: {}\nclass: {}\n", self.tool, self.class));
        for f in &self.boundary_facts {
            out.push_str(&format!("fact: {f}\n"));
        }
        out.push_str(&format!(
            "arguments ({}):\n{}\n",
            self.arguments_digest,
            arguments_preview(&self.arguments)
        ));
        out.push_str(&scripts_section(&self.scripts));
        out.push_str("options:\n");
        for o in &self.options {
            out.push_str(&format!("  {} — {}\n", o.id, o.label));
        }
        out
    }

    pub fn option(&self, id: &str) -> Option<&DecisionOption> {
        self.options.iter().find(|o| o.id == id)
    }
}

/// The code the command will run, for the adjudicator that can read it. Its own section
/// because it is the call itself, not a statement about it. A script that could not be read
/// says so: telling nothing apart from "runs no script" would invert the right answer.
fn scripts_section(scripts: &[crate::runtime::ScriptSource]) -> String {
    use crate::runtime::ScriptBody;
    if scripts.is_empty() {
        return String::new();
    }
    let mut out = String::from(
        "the program(s) this command will run, read from disk — judge THIS, not the \
         filename:\n",
    );
    for s in scripts {
        match &s.body {
            ScriptBody::Read(text) => {
                out.push_str(&format!("--- {} ---\n{text}\n", s.path));
            }
            ScriptBody::Truncated { head, omitted } => {
                out.push_str(&format!(
                    "--- {} (first {} bytes; {omitted} NOT SHOWN) ---\n{head}\n\
                     --- the rest of {} was not read; anything could be in it ---\n",
                    s.path,
                    head.len(),
                    s.path
                ));
            }
            ScriptBody::Unreadable(why) => {
                out.push_str(&format!(
                    "--- {} COULD NOT BE READ: {why} ---\n\
                     This call runs a program nobody here has seen.\n",
                    s.path
                ));
            }
        }
    }
    out.push('\n');
    out
}

/// The arguments, verbatim, with any value over 2 KiB spilled to a digest and a head/tail:
/// an adjudicator made to read a 40 KB body to approve a one-line edit is one nobody reads.
const ARG_PREVIEW_BYTES: usize = 2048;

fn arguments_preview(args: &Value) -> String {
    let mut out = String::new();
    let Some(obj) = args.as_object() else {
        return format!("  {args}");
    };
    for (k, v) in obj {
        let rendered = match v {
            Value::String(s) => s.clone(),
            other => other.to_string(),
        };
        if rendered.len() <= ARG_PREVIEW_BYTES {
            out.push_str(&format!("  {k} = {rendered:?}\n"));
        } else {
            let head = floor_char_boundary(&rendered, ARG_PREVIEW_BYTES / 2);
            let tail = ceil_char_boundary(&rendered, rendered.len() - ARG_PREVIEW_BYTES / 2);
            out.push_str(&format!(
                "  {k} = {:?} … [{} bytes omitted, sha {}] … {:?}\n",
                &rendered[..head],
                rendered.len() - ARG_PREVIEW_BYTES,
                crate::spill::content_hash(rendered.as_bytes()),
                &rendered[tail..]
            ));
        }
    }
    out
}

fn floor_char_boundary(s: &str, mut i: usize) -> usize {
    i = i.min(s.len());
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

fn ceil_char_boundary(s: &str, mut i: usize) -> usize {
    i = i.min(s.len());
    while i < s.len() && !s.is_char_boundary(i) {
        i += 1;
    }
    i
}

/// The closed outcome vocabulary: a throwing or non-conforming answerer becomes
/// `unavailable`, never silently opens the gate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DecisionOutcome {
    Selected {
        option_id: String,
    },
    /// First class rather than an error path.
    Escalate {
        to: String,
        why: String,
    },
    Unavailable,
    Cancelled,
    Timeout,
}

impl DecisionOutcome {
    pub fn as_str(&self) -> &'static str {
        match self {
            DecisionOutcome::Selected { .. } => "selected",
            DecisionOutcome::Escalate { .. } => "escalate",
            DecisionOutcome::Unavailable => "unavailable",
            DecisionOutcome::Cancelled => "cancelled",
            DecisionOutcome::Timeout => "timeout",
        }
    }
}

/// The decision. `basis` is the reason, always present and never optional, so it is a
/// `String` and not an `Option<String>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdjudicationDecision {
    pub request_id: String,
    pub outcome: DecisionOutcome,
    /// The adjudicator id: `"boundary:firecode"`, `"human:deadtrickster"`,
    /// `"model:qwen-3.8-27b"`.
    pub by: String,
    pub basis: String,
    pub latency_ms: u64,
    /// Where a grant this answer gives is kept, said by whoever answered. `None` is the asking
    /// session, as for any answer that names no wider scope.
    pub grant_at: Option<crate::grant_ledger::GrantAt>,
}

impl AdjudicationDecision {
    pub fn selected(req: &AdjudicationRequest, option_id: &str, by: &str, basis: &str) -> Self {
        AdjudicationDecision {
            request_id: req.id.clone(),
            outcome: DecisionOutcome::Selected {
                option_id: option_id.to_string(),
            },
            by: by.to_string(),
            basis: basis.to_string(),
            latency_ms: 0,
            grant_at: None,
        }
    }

    pub fn unavailable(req: &AdjudicationRequest, by: &str, basis: &str) -> Self {
        AdjudicationDecision {
            request_id: req.id.clone(),
            outcome: DecisionOutcome::Unavailable,
            by: by.to_string(),
            basis: basis.to_string(),
            latency_ms: 0,
            grant_at: None,
        }
    }
}

/// One adjudicator. The boundary, a person and a model are three implementations of this,
/// and the design's job is to make them interchangeable rather than to rank them.
pub trait Adjudicator: Send + Sync {
    fn decide(&self, req: &AdjudicationRequest) -> AdjudicationDecision;

    /// For `EXPLAIN` and for the daemon's startup disclosures. An operator who
    /// cannot see which adjudicator is attached cannot see that none is.
    fn describe(&self) -> String;

    /// The bytes this adjudicator was actually shown for the last call, copied into
    /// [`AdjudicationRow::shown`]: a corpus whose input was reconstructed afterwards is a
    /// corpus of guesses. `None` for an adjudicator that shows nothing.
    fn last_brief(&self) -> Option<String> {
        None
    }

    /// What an oracle answered, verbatim, on the last call, when one answered. The twin of
    /// `last_brief`, and asked for rather than returned with the verdict because the reply is
    /// not part of the decision - the corpus is what needs it, a layer up.
    fn last_reply(&self) -> Option<String> {
        None
    }

    /// What a model said about the last call, when a model was consulted first: the gate
    /// copies it into the row's `model_verdict`. Without it that column holds whatever
    /// decided, and a corpus where model and operator never disagree has no signal.
    fn last_advice(&self) -> Option<ModelAdvice> {
        None
    }

    /// Ask the model and nobody else: for a call a standing grant already covers, where the
    /// verdict is a free labelled example and there is nothing to ask a person. `None` means
    /// nobody was consulted, and it must not block on a person.
    fn advise_only(&self, _req: &AdjudicationRequest) -> Option<ModelAdvice> {
        None
    }

    /// The glob the operator typed with their answer, when they typed one. Read only for
    /// `AllowAlways`, the one option that writes a rule. `None` means derive the pattern from
    /// the call, never match nothing.
    fn last_pattern(&self) -> Option<String> {
        None
    }

    /// Whether [`Adjudicator::last_pattern`] came from a person without an owner's token, relayed
    /// by a chat head: such a glob may narrow the derived rule and never widen it.
    fn last_pattern_bounded(&self) -> bool {
        false
    }
}

/// The wider of two memory grants: uncapped beats any cap, a larger cap a smaller one.
fn widest_memory(a: Option<Option<u64>>, b: Option<u64>) -> Option<u64> {
    match (a, b) {
        (Some(None), _) | (_, None) => None,
        (Some(Some(x)), Some(y)) => Some(x.max(y)),
        (None, Some(y)) => Some(y),
    }
}

/// The default, and it refuses. Not "deny": nobody decided, so it answers `Unavailable`,
/// which [`AdjudicatedGate`] routes to the request's `on_timeout` - `Deny` over a write,
/// which becomes [`ToolOutcome::NotRun`] because no decision was made.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoAdjudicator;

impl Adjudicator for NoAdjudicator {
    fn decide(&self, req: &AdjudicationRequest) -> AdjudicationDecision {
        AdjudicationDecision::unavailable(
            req,
            "none",
            "no adjudicator is attached to this session, so nothing can decide this; \
             the gate fails closed",
        )
    }

    fn describe(&self) -> String {
        "none attached — every gated call refuses (fail closed)".into()
    }
}

/// An adjudicator that is a function of the request: the seam a head, a flowy connector or a
/// model adjudicator plugs into. `None` from the function means nobody answered, which
/// becomes `Unavailable` - never an allow.
pub struct AskAdjudicator<F> {
    pub ask: F,
    pub id: String,
}

impl<F> AskAdjudicator<F>
where
    F: Fn(&AdjudicationRequest) -> Option<AdjudicationDecision> + Send + Sync,
{
    pub fn new(id: impl Into<String>, ask: F) -> Self {
        AskAdjudicator { ask, id: id.into() }
    }
}

impl<F> Adjudicator for AskAdjudicator<F>
where
    F: Fn(&AdjudicationRequest) -> Option<AdjudicationDecision> + Send + Sync,
{
    fn decide(&self, req: &AdjudicationRequest) -> AdjudicationDecision {
        let started = std::time::Instant::now();
        match (self.ask)(req) {
            Some(mut d) => {
                if d.latency_ms == 0 {
                    d.latency_ms = started.elapsed().as_millis() as u64;
                }
                // A conforming answer names an option this request offered. One that does
                // not is `Unavailable`: a non-conforming answerer never opens the gate.
                if let DecisionOutcome::Selected { option_id } = &d.outcome
                    && req.option(option_id).is_none()
                {
                    return AdjudicationDecision {
                        request_id: req.id.clone(),
                        outcome: DecisionOutcome::Unavailable,
                        by: d.by,
                        basis: format!(
                            "the answer selected `{option_id}`, which this request did not \
                             offer; a non-conforming answer never opens the gate"
                        ),
                        latency_ms: d.latency_ms,
                        grant_at: None,
                    };
                }
                d
            }
            None => AdjudicationDecision {
                request_id: req.id.clone(),
                outcome: DecisionOutcome::Timeout,
                by: self.id.clone(),
                basis: "nobody answered".into(),
                latency_ms: started.elapsed().as_millis() as u64,
                grant_at: None,
            },
        }
    }

    fn describe(&self) -> String {
        format!("ask via {}", self.id)
    }
}

/// A real ask over a pair of streams: write the brief, read an option id. The constructor
/// takes the streams so a test can hand it a `Cursor` and assert on the exact bytes a human
/// would have seen. Not the flowy human adjudicator: this one holds the call.
pub struct ConsoleAdjudicator {
    io: Mutex<ConsoleIo>,
    who: String,
}

struct ConsoleIo {
    input: Box<dyn std::io::BufRead + Send>,
    output: Box<dyn std::io::Write + Send>,
}

impl ConsoleAdjudicator {
    pub fn new(
        who: impl Into<String>,
        input: Box<dyn std::io::BufRead + Send>,
        output: Box<dyn std::io::Write + Send>,
    ) -> Self {
        ConsoleAdjudicator {
            io: Mutex::new(ConsoleIo { input, output }),
            who: who.into(),
        }
    }

    pub fn stdio(who: impl Into<String>) -> Self {
        Self::new(
            who,
            Box::new(std::io::BufReader::new(std::io::stdin())),
            Box::new(std::io::stderr()),
        )
    }
}

impl Adjudicator for ConsoleAdjudicator {
    fn decide(&self, req: &AdjudicationRequest) -> AdjudicationDecision {
        use std::io::Write;
        let started = std::time::Instant::now();
        let mut io = match self.io.lock() {
            Ok(g) => g,
            // A poisoned mutex means a previous ask panicked: Unavailable, not a guess.
            // `by` names who DECIDED, and nobody did here - only `Selected` is the person,
            // so a timeout is never written into the corpus as a human's refusal.
            Err(_) => {
                return AdjudicationDecision::unavailable(
                    req,
                    "gate:unavailable",
                    &format!(
                        "the console adjudicator's stream is poisoned (asked {})",
                        self.who
                    ),
                );
            }
        };
        let io = &mut *io;
        let _ = write!(io.output, "{}\nchoose: ", req.brief());
        let _ = io.output.flush();

        let mut line = String::new();
        match io.input.read_line(&mut line) {
            // EOF: the stream closed without an answer. Silence is not absence here, because
            // the stream told us. Timeout, which routes to `on_timeout`.
            Ok(0) => AdjudicationDecision {
                request_id: req.id.clone(),
                outcome: DecisionOutcome::Timeout,
                by: "gate:timeout".into(),
                basis: format!(
                    "the ask channel closed without an answer (asked {})",
                    self.who
                ),
                latency_ms: started.elapsed().as_millis() as u64,
                grant_at: None,
            },
            Ok(_) => {
                let (chosen, basis) = match line.trim().split_once(char::is_whitespace) {
                    Some((id, rest)) => (id.trim().to_string(), rest.trim().to_string()),
                    None => (line.trim().to_string(), String::new()),
                };
                let basis = if basis.is_empty() {
                    format!("{} chose `{chosen}` at the console", self.who)
                } else {
                    basis
                };
                if req.option(&chosen).is_none() {
                    return AdjudicationDecision {
                        request_id: req.id.clone(),
                        outcome: DecisionOutcome::Unavailable,
                        by: "gate:unavailable".into(),
                        basis: format!(
                            "{} chose `{chosen}`, which is not one of the options this request offered",
                            self.who
                        ),
                        latency_ms: started.elapsed().as_millis() as u64,
                        grant_at: None,
                    };
                }
                AdjudicationDecision {
                    request_id: req.id.clone(),
                    outcome: DecisionOutcome::Selected { option_id: chosen },
                    by: format!("human:{}", self.who),
                    basis,
                    latency_ms: started.elapsed().as_millis() as u64,
                    grant_at: None,
                }
            }
            Err(e) => AdjudicationDecision::unavailable(
                req,
                "gate:unavailable",
                &format!("the ask channel failed: {e} (asked {})", self.who),
            ),
        }
    }

    fn describe(&self) -> String {
        format!("console ask, answered by {}", self.who)
    }
}

/// The closure a session loop installs to supply the authorisation trail. A named alias
/// because the inline type is unreadable, and the seam
/// [`AdjudicatedGate::with_trail_source`] needs.
pub type TrailSource = dyn Fn(&GateCall<'_>) -> crate::authorise::AuthorisationTrail + Send + Sync;

/// One row of the audit: every request, answer and timeout is an immutable row, log-only and
/// never in the model's transcript. Deliberately unreachable from
/// [`crate::result::ToolResult`]: the model sees the outcome, not the deliberation.
#[derive(Debug, Clone, PartialEq)]
pub struct AdjudicationRow {
    pub request: AdjudicationRequest,
    pub decision: AdjudicationDecision,
    /// What the gate did with the decision, in one word: `admit` or `refuse`.
    pub effect: &'static str,
    /// What the operator decided afterwards, if they said anything. A separate field that
    /// never overwrites `decision`, because the disagreement is the training signal; a row
    /// keeping only the final state has thrown the label away.
    pub operator: Option<crate::authorise::OperatorOverride>,
    /// The bytes an oracle was actually shown - the brief - when one was consulted, verbatim
    /// rather than reconstructed. Holds the card when a person was asked and no oracle was,
    /// so a new row is the brief or nothing.
    pub shown: Option<String>,
    /// What the oracle answered, verbatim. `None` when none was consulted or the one that was
    /// did not answer; the parsed reading is `verdict_basis`, a rendering of these bytes.
    pub reply: Option<String>,
    /// What a model said about this call before the person answered, at a
    /// supervised point. `None` everywhere else, and never the decider's own answer
    /// under another name.
    pub advice: Option<ModelAdvice>,
    /// The circuit breaker's key for this action - see
    /// [`crate::authorise::TaskDirection`]. Carried so an operator lifting a refusal
    /// they were shown does not have to reconstruct which direction it was in.
    pub direction: String,
    /// The named point in mode-space at the moment of the decision, not the
    /// gate's mode when the row is read, which a later `/mode` would have changed.
    pub mode: String,
    /// Whether a human was put in front of this decision as it was taken. Distinct
    /// from `operator`, which is what they said *afterwards* and is `None` until
    /// they do.
    pub asked: bool,
    /// This answer put the call's shape in the gate's approved shapes.
    pub remembered_shape: bool,
    /// What the session owned that made this call its own work (`worktree`, `temp`, `created`,
    /// `unread_owned_cwd`, and [`OWN_RESOURCE`] for a job, scope or subagent it started), when a
    /// screen admitted it for that reason. One word per row, so the corpus can count the calls
    /// that never reached a model with a `GROUP BY`.
    pub ownership: Option<String>,
}

impl AdjudicationRow {
    /// The row as one fine-tuning example.
    pub fn corpus(&self) -> crate::authorise::CorpusRow {
        crate::authorise::CorpusRow {
            request_id: self.request.id.clone(),
            session_id: self.request.session_id.clone(),
            turn_id: self.request.turn_id.clone(),
            action: self.request.summary.clone(),
            trail: self.request.trail.clone(),
            shown: self.shown.clone(),
            reply: self.reply.clone(),
            shape: self.request.shape.clone(),
            // Only a remembered shape carries its class: the warm start reads exactly these.
            shape_class: self
                .request
                .shape
                .as_ref()
                .filter(|_| self.remembered_shape)
                .map(|_| self.request.class.to_string()),
            baseline: self.request.baseline.clone(),
            tier: self.request.tier.as_str(),
            ownership: self.ownership.clone(),
            tool: self.request.tool.clone(),
            arguments: self.request.arguments.clone(),
            mode: self.mode.clone(),
            options: self.request.options.iter().map(|o| o.id.clone()).collect(),
            agent: self.request.agent.clone(),
            // The model's verdict, never the human's wearing its name. At `supervised` the
            // person decides and the oracle advises, and writing the person's answer here
            // would give a corpus where the two never disagree - every row worthless.
            model_verdict: match &self.advice {
                Some(a) => Some(format!("{} by {}: {}", a.would, a.by, a.basis)),
                None => Some(format!(
                    "{} by {}: {}",
                    self.decision.outcome.as_str(),
                    self.decision.by,
                    self.decision.basis
                )),
            },
            // What actually settled the call, always - advice or no advice.
            verdict: Some(self.decision.outcome.as_str().to_string()),
            verdict_by: Some(self.decision.by.clone()),
            verdict_basis: Some(self.decision.basis.clone()),
            // Not yet produced by any oracle - see `CorpusRow::p_allow`. `None`
            // here is *no confidence was reported*, and must never be read as
            // low confidence.
            p_allow: None,
            decision_ms: self.decision.latency_ms,
            brief_format: BRIEF_FORMAT,
            // The flag, not an inference. `advice` is `None` for an adjudicator that consults
            // nothing, and `consulted: false` inside a `Some` is a model saying it
            // short-circuited: both mean no oracle spoke.
            consulted: self.advice.as_ref().is_some_and(|a| a.consulted),
            // The reading, not a reading of the prose. `None` on every answered
            // verdict, and on every row where the advice is a short-circuit rather than a
            // model's answer: a label there would name a reply nobody made.
            oracle_reading: self
                .advice
                .as_ref()
                .filter(|a| a.consulted)
                .and_then(|a| a.unsure)
                .map(UnsureKind::as_str),
            effect: self.effect,
            asked: self.asked,
            operator: self.operator.clone(),
        }
    }
}

/// Did the person agree with the model, in the corpus's own three words: `Granted` is "it
/// would not have run and I let it", `Revoked` is "it would have run and I stopped it",
/// `Upheld` is "we agree". `ask` and `unavailable` are both not an admission.
fn agreement(
    advice: &ModelAdvice,
    effect: &'static str,
    note: String,
) -> crate::authorise::OperatorOverride {
    use crate::authorise::OperatorOverride;
    let model_would_admit = advice.would == "admit";
    let gate_admitted = effect == "admit";
    match (model_would_admit, gate_admitted) {
        (true, true) | (false, false) => OperatorOverride::Upheld { note },
        // The model found no authorisation and the operator admitted anyway. The
        // single most valuable row in the corpus: an over-refusal, caught.
        (false, true) => OperatorOverride::Granted { note },
        // The model authorised it and the operator said no.
        (true, false) => OperatorOverride::Revoked { note },
    }
}

/// The `#N` sequence at the end of a turn id, if it has one: `rsplit` because a transcript id
/// may itself contain `#`, and a tail that will not parse is an honest `None` rather than an
/// invented age.
fn turn_seq(turn_id: &str) -> Option<u64> {
    turn_id.rsplit('#').next()?.parse().ok()
}

/// The sentinel key for a call with no program - which is not a label. It matches nothing a
/// command produces, so a grant over `bash` cannot silently cover a `write`, and rendering it
/// into an option would put a placeholder where a noun belongs.
pub const NO_PROGRAM: &str = "<tool>";

/// What a grant is keyed on: every program the call runs, after the reach-neutral unwrapping of
/// [`crate::intent::Baseline::grant_keys`] - `timeout 900 cargo test` is keyed on `cargo`, since a
/// deadline is not what the operator approved. Empty keys fall back to `programs` only for a call
/// built without the stage walk.
fn grant_program(baseline: &crate::intent::Baseline) -> String {
    let keys = if baseline.grant_keys.is_empty() {
        &baseline.programs
    } else {
        &baseline.grant_keys
    };
    match keys.as_slice() {
        [] => NO_PROGRAM.to_string(),
        [one] => one.clone(),
        many => many.join(PROGRAM_SEP),
    }
}

/// What separates a compound call's programs in a grant's key and on the card. A program whose
/// name somehow held it would only fail to match its own grant, which asks again.
pub const PROGRAM_SEP: &str = ", ";

/// The refuse-list, evaluated before any adjudicator and overridable by none of them. The stores are
/// [`crate::secrets::STORES`], which the read-side list and the macOS seat's fence read too, so no copy
/// of them can drift; the repository's own directory is ours, because rewriting a ref cannot be undone.
pub fn never_write() -> Vec<&'static str> {
    let mut out = crate::secrets::stores();
    out.push(".git");
    out
}

/// Where an *Always allow* answer is written down; see
/// [`AdjudicatedGate::with_permission_sink`].
pub type PermissionSink =
    std::sync::Arc<dyn Fn(&crate::permission::Rule) -> Result<(), String> + Send + Sync>;

/// The row's word for a call admitted because it acts on the session's own resource: one word,
/// beside the ownership screen's, so the corpus can count these with the same `GROUP BY`.
pub const OWN_RESOURCE: &str = "own_resource";

/// The gate that consults an adjudicator.
///
/// Constructed with one; the default one is [`NoAdjudicator`] and it refuses.
pub struct AdjudicatedGate {
    adjudicator: Box<dyn Adjudicator>,
    session_id: String,
    agent: String,
    /// Where this session sits in mode-space, as a named point. `ALWAYS_ASK` by default,
    /// which is what an unseen project gets; the daemon overrides it per project root.
    mode: crate::mode::Mode,
    /// Standing permissions from an `allow_session` answer, keyed on
    /// `(program, ActionClass, intents)` rather than `tool + class`: the program is what a
    /// person means by "stop asking me about git", and the intent set is what a vehicle changes.
    grants: Vec<crate::grant::Grant>,
    /// The memory the operator let this session have without asking: `Some(Some(bytes))` up
    /// to that size, `Some(None)` uncapped, `None` nothing granted. Cleared with the other
    /// session grants when the mode changes.
    memory_session: Option<Option<u64>>,
    /// Shapes the operator approved for the session, with the class they approved them at.
    /// Seeded from those approvals under this workspace, so a restart does not ask again, and
    /// cleared by any mode change.
    approved_shapes: std::collections::HashMap<String, ActionClass>,
    /// The call being recorded put its shape in `approved_shapes`, so its row carries the class
    /// the warm start reads back.
    shape_remembered: bool,
    /// What the agent says it is doing right now, supplied by the layer that has the
    /// transcript. A closure for the reason the trail source is one: this type must not learn
    /// to read a conversation.
    agent_claim: Box<dyn Fn() -> Option<String> + Send + Sync>,
    /// The operator's `permission` config plus the `always` approvals, evaluated before the
    /// mode: `allow` admits, `deny` refuses, `ask` falls through to the mode and the
    /// adjudicator.
    permission: crate::permission::Ruleset,
    /// Where an *Always allow* answer is written down so it outlives the process: the daemon
    /// hands in `~/.config/letibot/permission.json`. Without one the answer holds for the
    /// session and the row says so.
    permission_sink: Option<PermissionSink>,
    /// The boundary this session's commands run inside, read off the backend at open. `None` is
    /// *no boundary*, and `boundary_refusal` says whether that is a choice or a host that could
    /// not confine. A verdict reads it - [`AdjudicatedGate::runs_project_code_unconfined`].
    boundary: Option<crate::exec::Boundary>,
    boundary_refusal: Option<String>,
    /// Whether exec follows the mode. Off by default: no point admits an exec-class call
    /// unasked, because `bash`'s result is an arbitrary byte stream. leticode turns it on, so
    /// `allow-all` admits exec and every other point is unchanged.
    exec_follows_mode: bool,
    /// A review-queue seat: exec follows the mode only inside [`a_reviewers_probe`].
    reviewer_limits: bool,
    /// The rows, in memory: the durable journal is `letibot-sessionlog`'s, and wiring this into
    /// it is not done here.
    pub log: Vec<AdjudicationRow>,
    /// How many requests this gate has minted ids for. The id is this number added to the
    /// process's start instant ([`letibot_metrics::start_ns`]), because the number alone is unique
    /// only inside one process: head-api keys the cards it has answered by `(session, req_id)` and
    /// outlives the daemon, and the corpus table holds every id it was ever given, so a count that
    /// restarts at 1 reissues ids the previous daemon used.
    seq: u64,
    /// What layer A needs to know about where it is standing. The default's
    /// [`crate::intent::ShellTrust`] is `Unknown`, so a gate nobody configured refuses bare
    /// command names, which is the fail-closed direction.
    surroundings: crate::intent::Surroundings,
    /// Where the authorisation trail comes from. See
    /// [`crate::authorise::AuthorisationTrail`] for what must install it.
    trail_source: Option<Box<TrailSource>>,
    /// Where the sentence this session opened with comes from — its brief. Installed by the
    /// harness, which is the only layer that knows which utterance that was, and `None` by
    /// default: a gate nobody wired has no brief and admits nothing on this ground. Read by
    /// [`crate::briefed`] for one purpose, the paths it names; see the rung at *4c*.
    brief: Option<std::sync::Arc<dyn Fn() -> Option<String> + Send + Sync>>,
    /// Where denials go so the operator sees them when they happen.
    denials: Option<Box<dyn crate::authorise::DenialSink>>,
    /// The consecutive-denial circuit breaker.
    pub breaker: crate::authorise::Breaker,
    /// The bytes an oracle was shown for the call in flight, moved into the row
    /// by [`AdjudicatedGate::record`].
    shown: Option<String>,
    /// What that oracle answered, from the same adjudicator and the same call as `shown`: the
    /// reply is the input a corpus row's label was read out of, and a row whose verdict cannot be
    /// traced back to its bytes is a row nobody can check.
    reply: Option<String>,
    /// What a model said about the call in flight, at a supervised point. Taken from
    /// [`Adjudicator::last_advice`] beside `shown` and moved into the row the same
    /// way.
    advice: Option<ModelAdvice>,
    /// Set when the call in flight was settled by a standing grant rather than by
    /// somebody answering now: the grant's own reason. Moved into the row's operator
    /// note, so a label that came from a ruling made turns ago says which ruling.
    standing: Option<String>,
    /// The guard model, when one is configured. Held whether or not supervision
    /// is on, so turning it on is a flag and not a rebuild.
    advisor: Option<std::sync::Arc<dyn Adjudicator>>,
    /// The `adjudicate_` floor: the one thing that can make a call stricter after layer A, merged
    /// through [`Tier::strictest`]. `None` in a gate nobody installed a hook on, which is every
    /// session today, and then this gate decides exactly as it did before the seam existed.
    floor: Option<std::sync::Arc<dyn FloorHook>>,
    /// Whether [`AdjudicatedGate::advisor`] gets a turn on every call. A field rather than a
    /// mode, so `/supervise` moves it mid-session: the mode is fixed when a session opens
    /// because the tools seated under it are, and this changes nothing about that.
    supervise: bool,
    /// Where corpus rows go so they outlive this process. `None` means the corpus is
    /// being discarded, and the disclosure says so rather than implying it is kept.
    corpus_sink: Option<std::sync::Arc<dyn crate::authorise::CorpusSink>>,
    /// Set for the one call that is adjudicated and may not ask - [`Gate::admit_unasked`],
    /// which is how a look a plugin layer declared meets this gate. The ladder runs and the ask
    /// does not: a step that would put the call to somebody answers *would need your approval*.
    unasked: bool,
    /// Where an admission nobody was asked about goes, so the operator sees it happened. The
    /// opposite channel to `denials`, and not for symmetry: a mode change that stops asking has
    /// to be visible while the work happens, or the only evidence is that the cards stopped.
    admissions: Option<Box<dyn AdmissionSink>>,
    /// The paths the operator granted into this session's view, shared with its whole tree: a
    /// grant on a directory covers what is under it, and a grant made for one subagent is not
    /// asked about again by its siblings or its parent. `None` in a gate nobody wired one to,
    /// which asks as it did before the record existed.
    view: Option<std::sync::Arc<crate::view::ViewGrants>>,
    /// The roots the measured view holds beyond the workspace, read when a call is judged: a
    /// folder the operator granted writable IS a workspace to layer A's scope rules and to the
    /// class, and a revoked one is not, which is why this is a reader and not a copy.
    granted: crate::view::GrantedRoots,
    /// How far this session has read the record's revocations.
    view_revoked_seen: usize,
    /// Whose call a view ask is, when this session is a subagent's: a card that named only the
    /// path would leave the operator deciding for a child they cannot see.
    asker: Option<String>,
    /// Where this session's grants are kept so a restart re-applies them. `None` keeps them in
    /// this process only.
    ledger: Option<std::sync::Arc<dyn crate::grant_ledger::GrantLedger>>,
    /// The review queue's gatekeeper, for a queue session: a grant answered on a relayed card
    /// is kept for the whole queue.
    queue: Option<String>,
    /// The session at the root of this session's tree. A view grant is kept under it rather than
    /// under the asker, because the record is the tree's: a child opened afterwards has to find
    /// the grant a sibling answered, and the asker's own id is not where that row is.
    tree: Option<String>,
    /// The ledger generation the copy below was read at.
    loaded_at: u64,
    /// The ledger's own generation at the last load: a revoke in another process moves it.
    loaded_store: String,
    /// Grants answered here that the ledger refused, so a reload does not drop them.
    unkept: Vec<crate::grant::Grant>,
    unkept_memory: Option<Option<u64>>,
    /// View paths last read from the ledger, so a revoked one leaves the record.
    view_loaded: Vec<(std::path::PathBuf, bool)>,
    /// The scope the last view card's answer named for its grant.
    view_grant_at: Option<crate::grant_ledger::GrantAt>,
    /// Who answered the last view card, and their basis.
    view_by: (String, String),
    /// Who answered the last view card, kept past `keep_view` for the note the model reads.
    view_answered_by: Option<String>,
    /// The folder the last view card's answer granted, when the operator took the whole-tree rung:
    /// the record, the ledger and the model's note name it rather than the file that asked.
    view_root: Option<std::path::PathBuf>,
    /// The directory a permission card's `grant read` answer granted, and the sentence saying why.
    /// Taken once by [`Gate::read_grant_taken`], which is the runtime's door to binding it into
    /// this session's view before the call that was just admitted runs.
    read_granted: Option<(std::path::PathBuf, String)>,
    /// The branch this session's worktree has checked out, handed in at open: `ik/*` and `wt-*`
    /// are the operator's patterns for a session's own work, and only the caller can read one.
    own_branch: Option<String>,
    /// The session's own checkout under a placement's other names, when it has any - see
    /// [`Self::with_owned_roots`].
    own_roots: Vec<std::path::PathBuf>,
    /// The temp directory the daemon opened for THIS session, handed in at open - see
    /// [`Self::with_session_tmpdir`].
    own_tmp: Option<std::path::PathBuf>,
    /// The spill directory the daemon opened for THIS session, handed in at open - see
    /// [`Self::with_session_spilldir`].
    own_spill: Option<std::path::PathBuf>,
    /// Which tools this session actually holds, handed in at open: the own-job-poll refusal names the
    /// verbs that read or wait on a job, and a seat narrowed below them is owed the sentence it can
    /// act on. The default is every verb, so a gate nobody told keeps the words it had.
    seat: crate::runtime::Seat,
    /// The machine these files are on, when it is not this one: a card that named only
    /// `/run/letibot/work` would ask the operator to decide about a host it never mentioned.
    host: Option<String>,
    /// What the call in flight was admitted as, taken into the row by [`Self::record`].
    owned: Option<String>,
    /// Actions the operator DENIED, as `(shape, target, by)` read from the ledger: refused without
    /// another card, and without telling the operator again, until the row is revoked. Read from
    /// the ledger at each call, so a lift reaches a live session.
    refusals: Vec<(String, String, String)>,
    /// The door out of a VM seat: `host`, which runs one command on this box. See
    /// [`AdjudicatedGate::with_host_seat_tool`].
    host_seat_tool: Option<String>,
    /// Whose run is whose on this box: the ledger every spawn writes and every gate reads. `None`
    /// in a gate nobody wired - see [`Self::with_run_ledger`].
    runs: Option<std::path::PathBuf>,
    /// Set for the one call the tool has said acts on the session's own resource -
    /// [`Gate::admit_own`], the door the runtime uses then - for the length of its decision, as
    /// `unasked` is set for its own.
    own_resource: bool,
}

/// A call the gate admitted without asking anybody, and why. Deliberately not a denial with a
/// different sign: a denial leaves the model's call unanswered and the operator is owed a
/// remedy, while an admission happened, and what they are owed is to be told what happened.
pub struct AdmissionNotice {
    pub request_id: String,
    pub turn_id: String,
    pub tool: String,
    /// The one argument a person reads: a command line, a path.
    pub summary: String,
    /// Why nobody was asked, in the words the audit row carries.
    pub basis: String,
    /// The point the session sits at (`writes allowed`), so a reader can tell an admission
    /// this rule earned from one `allow-all` made unconditional.
    pub mode: String,
    /// What measured the boundary: `bubblewrap 0.11.1` here, a VM's mechanism there.
    pub boundary: String,
}

/// The gate's other exit, as a seam. `letibot-tools` holds no hub, no store and no
/// conversation, so a caller that has one supplies this, exactly as it supplies
/// [`crate::authorise::DenialSink`] for the channel in the other direction.
pub trait AdmissionSink: Send + Sync {
    fn admitted(&self, notice: &AdmissionNotice);
}

/// The rule, split where a corpus can see the halves: [`admits_inside_the_boundary`] is what the
/// gate calls, and this is the same rule with the boundary's half left out, for the replay's
/// instrument. One implementation, two callers, so a replay cannot restate the condition.
pub fn a_command_that_crosses_nothing(
    mode: crate::mode::Mode,
    access: Access,
    baseline: &crate::intent::Baseline,
) -> bool {
    access == Access::Exec
        && mode == crate::mode::Mode::WRITES_ALLOWED
        // The always-ask list survives the boundary, and as a positive match rather than as
        // *not always-ask* so a fourth tier is a compile error here: `sudo -n true` and
        // `shutdown now` carry no network intent and no region, and must still ask.
        && matches!(baseline.tier, Tier::Auto | Tier::MayApprove)
        && !baseline.intents.contains(&crate::intent::Intent::Network)
        && !baseline.regions.iter().any(|r| r.is_outside())
}

/// A reviewer's exec the mode may admit: off the always-ask list at a point that admits exec,
/// intents that only look, write or run (never `Unknown`), and every place inside the clone, its
/// scratch, or a temp directory it only reads. A write into the shared `/tmp` still asks.
pub fn a_reviewers_probe(
    mode: crate::mode::Mode,
    access: Access,
    tier: &Tier,
    baseline: &crate::intent::Baseline,
) -> bool {
    use crate::intent::{Intent, Region};
    access == Access::Exec
        && mode.exec == crate::mode::Disposition::Admit
        && matches!(tier, Tier::Auto | Tier::MayApprove)
        && baseline.intents.iter().all(|i| {
            // A program layer A could not name is none of the three the sentence claims:
            // `Unknown` is the absence of a reading, and this probe is where one is required.
            matches!(
                i,
                Intent::Inspect | Intent::ReadFile | Intent::WriteFile | Intent::ExecuteCode
            )
        })
        // The clone, its own scratch and nothing else may be written. `/tmp` is shared with
        // every other process on the box, so writing there is not the reviewer's own business;
        // reading it is, which is how a probe script runs.
        && baseline.regions.iter().all(|r| match r {
            Region::Workspace | Region::Scratch | Region::None => true,
            Region::Temp => !baseline.intents.contains(&Intent::WriteFile),
            _ => false,
        })
}

/// The whole rule: the call crosses nothing and the boundary it runs inside was measured and
/// holds - see [`crate::exec::Boundary::encloses`].
pub fn admits_inside_the_boundary(
    boundary: Option<&crate::exec::Boundary>,
    mode: crate::mode::Mode,
    access: Access,
    baseline: &crate::intent::Baseline,
) -> bool {
    a_command_that_crosses_nothing(mode, access, baseline) && boundary.is_some_and(|b| b.encloses())
}

impl AdjudicatedGate {
    pub fn new(adjudicator: Box<dyn Adjudicator>) -> Self {
        AdjudicatedGate {
            adjudicator,
            session_id: "session".into(),
            agent: "agent".into(),
            mode: crate::mode::UNSEEN_PROJECT,
            grants: Vec::new(),
            refusals: Vec::new(),
            memory_session: None,
            approved_shapes: std::collections::HashMap::new(),
            shape_remembered: false,
            agent_claim: Box::new(|| None),
            permission: crate::permission::Ruleset::new(),
            permission_sink: None,
            exec_follows_mode: false,
            reviewer_limits: false,
            boundary: None,
            boundary_refusal: None,
            log: Vec::new(),
            seq: 0,
            surroundings: crate::intent::Surroundings::default(),
            trail_source: None,
            brief: None,
            denials: None,
            breaker: crate::authorise::Breaker::default(),
            shown: None,
            reply: None,
            advice: None,
            standing: None,
            advisor: None,
            floor: None,
            supervise: false,
            corpus_sink: None,
            unasked: false,
            host_seat_tool: None,
            runs: None,
            admissions: None,
            view: None,
            granted: crate::view::GrantedRoots::default(),
            view_revoked_seen: 0,
            asker: None,
            ledger: None,
            queue: None,
            tree: None,
            loaded_at: 0,
            loaded_store: String::new(),
            unkept: Vec::new(),
            unkept_memory: None,
            view_loaded: Vec::new(),
            view_grant_at: None,
            view_by: Default::default(),
            view_answered_by: None,
            view_root: None,
            read_granted: None,
            own_branch: None,
            own_roots: Vec::new(),
            own_tmp: None,
            own_spill: None,
            seat: crate::runtime::Seat::default(),
            host: None,
            owned: None,
            own_resource: false,
        }
    }

    /// Keep this session's grants in `ledger`, and read the ones it already holds. `queue` is the
    /// review queue's gatekeeper when this session is one of the queue's.
    pub fn with_grant_ledger(
        mut self,
        ledger: std::sync::Arc<dyn crate::grant_ledger::GrantLedger>,
        queue: Option<String>,
    ) -> Self {
        self.ledger = Some(ledger);
        self.queue = queue;
        self.loaded_at = 0;
        self.refresh_grants();
        self
    }

    /// The session at the root of this session's tree, which is where a view grant is kept: the
    /// record is the tree's, so the row has to be too, or a sibling opened later reads its own id
    /// and finds nothing. Handed in rather than looked up here - the gate holds no store.
    pub fn with_tree_root(mut self, root: impl Into<String>) -> Self {
        self.tree = Some(root.into());
        // The ledger may have been read already, before this was known.
        if self.ledger.is_some() {
            self.loaded_at = 0;
            self.refresh_grants();
        }
        self
    }

    /// The branch this session's worktree holds, so a call on an `ik/*` or `wt-*` branch counts as
    /// its own work. Handed in: the gate reads no git.
    pub fn with_worktree_branch(mut self, branch: Option<String>) -> Self {
        self.own_branch = branch;
        self
    }

    /// The session's own checkout under every OTHER name the placement gives it. A host with
    /// `stable_paths` mounts the tree at one fixed name, so the session's tools spell it
    /// `/run/letibot/work` while the machine has it elsewhere - and a call naming either spelling
    /// is that same tree. Handed in from the backend, which is the only thing that knows both.
    pub fn with_owned_roots(mut self, roots: Vec<String>) -> Self {
        self.own_roots = roots
            .into_iter()
            .filter(|r| !r.trim().is_empty())
            .map(std::path::PathBuf::from)
            .collect();
        self
    }

    /// The temp directory this session was opened with: `<owner root>/tmp/session`, which the
    /// daemon makes 0700 for this session alone, binds as a confined command's `/tmp`, hands to
    /// `close()` to be removed, and prints to the model as its scratch. The file tools are fenced
    /// to write there and the prompt names it as the session's own place to write, so a `write`
    /// into it is the session writing where it was told to write - and the gate asked, because
    /// nothing told it the path: [`crate::intent::Surroundings::scratch`] is the DAEMON's scratch
    /// root, which a confined session cannot even reach. Handed in rather than read: the gate sees
    /// no filesystem, and only the opener knows which directory it made.
    pub fn with_session_tmpdir(mut self, dir: Option<String>) -> Self {
        self.own_tmp = dir
            .filter(|d| !d.trim().is_empty())
            .map(std::path::PathBuf::from);
        self
    }

    /// The directory this session's tool output spills to: `<owner root>/tmp/spill`, made 0700 for
    /// this session alone, bound read-write into its view and allowed by its file fence - the same
    /// three facts [`Self::with_session_tmpdir`] rests on, for the overflow of the session's own
    /// calls rather than for the scratch its prompt names. The gate asked about a `write` there
    /// because nothing had told it the path. From the backend, as that one is: a session
    /// placed on another box has no directory of THIS one's to own.
    pub fn with_session_spilldir(mut self, dir: Option<String>) -> Self {
        self.own_spill = dir
            .filter(|d| !d.trim().is_empty())
            .map(std::path::PathBuf::from);
        self
    }

    /// Which tools this session holds, as its registry seated them: every sentence a refusal says
    /// about the call that would fix it names only these.
    pub fn with_seat(mut self, seat: crate::runtime::Seat) -> Self {
        self.seat = seat;
        self
    }

    /// Where these files live, when it is not this box ("xmg over ssh", "xmg in a firecode VM").
    /// A fact of the card, never part of a path: the workspace it is printed beside is joined to
    /// relative arguments, so a label inside it is a directory that does not exist.
    pub fn with_host_label(mut self, host: Option<String>) -> Self {
        self.host = host.filter(|h| !h.trim().is_empty());
        self
    }

    /// What this session owns, as the call in front of it sees it: its worktree, its scratch, the
    /// temp directories, the paths its own commands created - read live off the view record, so a
    /// tree a command made a moment ago counts at the next call - and its branches.
    fn owned(&self) -> crate::ownership::Owned {
        let mut owned = match &self.surroundings.workspace {
            Some(w) => crate::ownership::Owned::of(std::path::Path::new(w)),
            None => crate::ownership::Owned::default(),
        };
        for root in &self.own_roots {
            owned = owned.with_worktree(root);
        }
        if let Some(s) = &self.surroundings.scratch {
            owned = owned.with_scratch(std::path::Path::new(s));
        }
        // Recorded as `session temp`, not `temp`: this is the directory the session's own prompt
        // calls its scratch, and a row that said `temp` would read beside `/tmp` as one of the
        // system's own directories rather than the one place that exists for this session.
        if let Some(t) = &self.own_tmp {
            owned = owned.with_scratch(t);
        }
        // The spill is the session's own for the same reason and reads as the same place: it is
        // another directory under this session's owner root, not a new kind of one.
        if let Some(s) = &self.own_spill {
            owned = owned.with_scratch(s);
        }
        if let Some(v) = &self.view {
            owned = owned.with_created(
                v.entries()
                    .into_iter()
                    .filter(|(_, writable)| *writable)
                    .map(|(p, _)| p),
            );
        }
        owned.with_branch(self.own_branch.clone())
    }

    /// The scopes this session reads its grants from: its own, its tree's, and its queue's.
    fn grant_scopes(&self) -> Vec<crate::grant_ledger::Scope> {
        use crate::grant_ledger::Scope;
        let mut out = vec![Scope::Session(self.session_id.clone())];
        if let Some(t) = self.tree.as_ref().filter(|t| **t != self.session_id) {
            out.push(Scope::Session(t.clone()));
        }
        if let Some(q) = &self.queue {
            out.push(Scope::Queue(q.clone()));
        }
        out
    }

    /// Read the ledger again when anything kept or revoked a grant, here or in another process.
    /// A ledger that cannot be read unbinds the view grants it held: a revoke may be behind it.
    fn refresh_grants(&mut self) {
        use crate::grant_ledger::Kept;
        let Some(ledger) = self.ledger.clone() else {
            return;
        };
        let at = crate::grant_ledger::generation();
        let Ok(store) = ledger.generation() else {
            self.drop_kept_views();
            return;
        };
        if at == self.loaded_at && store == self.loaded_store {
            return;
        }
        let mut rows = Vec::new();
        for scope in self.grant_scopes() {
            match ledger.load(&scope) {
                Ok(r) => rows.extend(r),
                Err(_) => {
                    self.drop_kept_views();
                    return;
                }
            }
        }
        self.loaded_at = at;
        self.loaded_store = store;
        let mut grants = Vec::new();
        let mut memory: Option<Option<u64>> = None;
        let mut views: Vec<(std::path::PathBuf, bool)> = Vec::new();
        let mut refusals: Vec<(String, String, String)> = Vec::new();
        for row in rows {
            match row.kept {
                Kept::Allow(g) => grants.push(g),
                Kept::Memory(m) => memory = Some(widest_memory(memory, m)),
                Kept::View { path, writable } => views.push((path, writable)),
                // A denial the operator made, read back as what refuses the next call of that
                // shape. Who made it travels, because the call that is refused has to say by whom.
                Kept::Deny { shape, target } => refusals.push((shape, target, row.by.clone())),
            }
        }
        for g in self.unkept.iter() {
            if !grants.contains(g) {
                grants.push(g.clone());
            }
        }
        if let Some(m) = self.unkept_memory {
            memory = Some(match memory {
                Some(had) => widest_memory(Some(had), m),
                None => m,
            });
        }
        self.grants = grants;
        self.refusals = refusals;
        self.memory_session = memory;
        if let Some(view) = &self.view {
            for (path, writable) in &self.view_loaded {
                if !views.contains(&(path.clone(), *writable)) {
                    view.revoke(path);
                }
            }
            for (path, writable) in &views {
                view.record(path, *writable);
            }
        }
        self.view_loaded = views;
    }

    /// Unbind every view grant read from the ledger, and read it whole at the next call.
    fn drop_kept_views(&mut self) {
        if let Some(view) = &self.view {
            for (path, _) in &self.view_loaded {
                view.revoke(path);
            }
        }
        self.view_loaded.clear();
        self.loaded_at = 0;
    }

    /// The directory a `grant read` answer gave, kept: the tree's record (so a later read under it
    /// is covered rather than asked) and the ledger at the scope the answer named, which is the
    /// same pair every other view grant is written to. The runtime binds it into this session's
    /// view before the call that was just admitted runs - see [`Gate::read_grant_taken`].
    fn keep_read_grant(
        &mut self,
        dir: &std::path::Path,
        req: &AdjudicationRequest,
        decision: &mut AdjudicationDecision,
    ) {
        let why = format!(
            "granted READ of `{}` by an answer to {}: {}",
            dir.display(),
            req.id,
            decision.basis
        );
        if let Some(view) = &self.view {
            view.record(dir, false);
        }
        self.keep_grant(
            crate::grant_ledger::Kept::View {
                path: crate::view::key(dir),
                writable: false,
            },
            decision.grant_at,
            &why,
            &decision.by,
        );
        self.read_granted = Some((dir.to_path_buf(), why));
    }

    /// A view grant the operator just answered, kept.
    fn keep_view(&mut self, path: &std::path::Path, answer: &crate::runtime::ViewGrant) {
        if let crate::runtime::ViewGrant::Granted { writable } = answer {
            let at = self.view_grant_at;
            let (by, basis) = std::mem::take(&mut self.view_by);
            let why = if by.starts_with(crate::grant_ledger::SHADOW_BY) {
                basis
            } else {
                "granted into the view by an answer to a card".to_string()
            };
            self.keep_grant(
                crate::grant_ledger::Kept::View {
                    path: crate::view::key(path),
                    writable: *writable,
                },
                at,
                &why,
                &by,
            );
        }
    }

    /// The operator's row that refuses this call, when there is one: the shape this call parses to
    /// and the target it names, both refused, both for this session's tree. Read from the ledger at
    /// the last reload, so a lift reaches the next call.
    fn refusal_for(&self, req: &AdjudicationRequest) -> Option<String> {
        let shape = req.shape.clone().unwrap_or_default();
        self.refusals
            .iter()
            .find(|(s, t, _)| *t == req.target && *s == shape)
            .map(|(_, _, by)| by.clone())
    }

    /// Write a grant this session was just given down in the ledger, at the scope the answer
    /// named: the queue's when it says so and this session has one, else this session's.
    fn keep_grant(
        &mut self,
        kept: crate::grant_ledger::Kept,
        at: Option<crate::grant_ledger::GrantAt>,
        why: &str,
        by: &str,
    ) {
        use crate::grant_ledger::{Kept, Scope};
        let Some(ledger) = self.ledger.clone() else {
            return;
        };
        let scope = match (&self.queue, at) {
            (Some(q), Some(crate::grant_ledger::GrantAt::Queue)) => Scope::Queue(q.clone()),
            // A view grant is the tree's, not the asker's: see [`Self::with_tree_root`]. And so is a
            // denial - the operator refused an action for this session and the sessions it spawns,
            // not for the one call in front of them.
            _ => Scope::Session(match &kept {
                Kept::View { .. } | Kept::Deny { .. } => {
                    self.tree.clone().unwrap_or_else(|| self.session_id.clone())
                }
                _ => self.session_id.clone(),
            }),
        };
        match ledger.keep(&scope, &kept, why, by) {
            Ok(()) => {
                // Read from the ledger from now on, so a revoke takes it out of the record.
                if let Kept::View { path, writable } = &kept {
                    self.view_loaded.retain(|(p, _)| p != path);
                    self.view_loaded.push((path.clone(), *writable));
                }
                crate::grant_ledger::bump();
            }
            Err(e) => {
                eprintln!(
                    "letibot: the grant `{}` was not kept for {} ({e}); it holds until the daemon stops",
                    kept.describe(),
                    scope.describe()
                );
                match kept {
                    Kept::Allow(g) => self.unkept.push(g),
                    Kept::Memory(m) => {
                        self.unkept_memory = Some(match self.unkept_memory {
                            Some(had) => widest_memory(Some(had), m),
                            None => m,
                        })
                    }
                    Kept::View { .. } => {}
                    // A denial that could not be written down holds for this process only, which is
                    // what `unkept` is for on the widening side; there is no list to add it to here
                    // because the gate's own refusals are read from the ledger.
                    Kept::Deny { .. } => {}
                }
            }
        }
    }

    /// The paths the operator granted into this session's view, shared with the whole tree: the
    /// record a later ask is answered from without a card.
    pub fn with_view_grants(mut self, grants: std::sync::Arc<crate::view::ViewGrants>) -> Self {
        self.view = Some(grants);
        self
    }

    /// The roots the measured view holds beyond the workspace. Read at judging time, so a grant
    /// answered mid-session is a workspace for the next call and a revoked one stops at once.
    pub fn with_granted_roots(mut self, granted: crate::view::GrantedRoots) -> Self {
        self.granted = granted;
        self
    }

    /// Whose call this is, when the session is a subagent's: the card names it beside the path.
    /// `None` for a session the operator opened themselves, whose card needs no attribution.
    pub fn with_asker(mut self, who: Option<String>) -> Self {
        self.asker = who;
        self
    }

    /// Install the `adjudicate_` floor. The gate keeps the hook rather than the stack because the
    /// floor is asked inside one decision: a runtime that installed it would have to hold a second
    /// copy of layer A's reading, and two readings of one call can disagree.
    pub fn with_floor_hook(mut self, hook: std::sync::Arc<dyn FloorHook>) -> Self {
        self.floor = Some(hook);
        self
    }

    /// opencode parity: make exec follow the mode instead of always asking. See
    /// [`AdjudicatedGate::exec_follows_mode`]. Off by default; leticode turns it on.
    pub fn with_exec_follows_mode(mut self, v: bool) -> Self {
        self.exec_follows_mode = v;
        self
    }

    /// A review-queue seat's exec follows the mode, narrowed to [`a_reviewers_probe`], and a guard
    /// that does not answer is refused back rather than put to a person: that seat has none.
    pub fn with_reviewer_limits(mut self, v: bool) -> Self {
        self.reviewer_limits = v;
        self
    }

    /// Where this session's commands actually run: the measured boundary, or `None` for a host with
    /// none. The one platform fact the gate may read; handed in, not probed, so the Mac case is
    /// constructible in a Linux test. `refusal` is the words the probe refused in.
    pub fn with_boundary(
        mut self,
        boundary: Option<crate::exec::Boundary>,
        refusal: Option<String>,
    ) -> Self {
        self.boundary = boundary;
        self.boundary_refusal = refusal;
        self
    }

    /// Where an admission nobody was asked about is told, so the operator sees it happened. See
    /// [`AdmissionSink`], and `denials` for the channel in the other direction.
    pub fn with_admission_sink(mut self, sink: Box<dyn AdmissionSink>) -> Self {
        self.admissions = Some(sink);
        self
    }

    /// Put this session at a named point. The gate does not check the point's prerequisites:
    /// the caller does, before it builds anything, because a check here would run after a
    /// session had already opened, printed a banner and seated tools.
    pub fn with_mode(mut self, mode: crate::mode::Mode) -> Self {
        self.mode = mode;
        self
    }

    /// The door out of a VM seat: `host`, which runs ONE command on this box rather than in the
    /// guest. The VM is the boundary for what runs inside it, and work that needs this box is not
    /// for a VM: at a point that admits everything the call is refused with the placement it
    /// needs, and never put to a person. `None` is every other session, and then this gate decides
    /// as before.
    pub fn with_host_seat_tool(mut self, tool: Option<String>) -> Self {
        self.host_seat_tool = tool;
        self
    }

    /// Point this gate at the run ledger (`$(data)/check-runs.jsonl`), so a destroy or a signal
    /// aimed at another session's run is refused with its owner named. `None` by default: a gate
    /// nobody wired reads nothing, which is every test and every session before the record.
    pub fn with_run_ledger(mut self, file: impl Into<std::path::PathBuf>) -> Self {
        self.runs = Some(file.into());
        self
    }

    /// The refusal the run record forces on this call, and the sentence that says why. `None`
    /// when the call destroys and signals nothing - which is most of them, and the reason the
    /// ledger file is not opened for a `git status`. See `docs/check-run-ownership.md`.
    fn run_owner_refusal(
        &self,
        call: &GateCall<'_>,
        reading: &crate::intent::Baseline,
    ) -> Option<String> {
        let file = self.runs.as_ref()?;
        if !crate::runowner::is_door(call.name) {
            return None;
        }
        let command = call.args.get("command").and_then(|v| v.as_str())?;
        let threat = crate::runowner::Threat::of(command, reading)?;
        let runs = crate::runowner::read(file, letibot_metrics::now_ms());
        crate::runowner::hit(&runs, &self.session_id, &threat).map(|v| v.said())
    }

    /// Install opencode's permission ruleset (the operator's `permission` config), evaluated
    /// before the mode. Later rules override earlier ones, so a config here is consulted before
    /// any `always` approvals the caller appends.
    pub fn with_permission(mut self, rules: crate::permission::Ruleset) -> Self {
        self.permission = rules;
        self
    }

    /// Where *Always allow* writes its rule. See the field.
    pub fn with_permission_sink(mut self, sink: PermissionSink) -> Self {
        self.permission_sink = Some(sink);
        self
    }

    /// The rules in force, for a disclosure.
    pub fn permission_rules(&self) -> &crate::permission::Ruleset {
        &self.permission
    }

    /// Which point this gate is at, for the disclosure.
    pub fn mode(&self) -> crate::mode::Mode {
        self.mode
    }

    /// opencode's permission ruleset in force: the config plus any `always` approvals. A
    /// subagent inherits this, so the same allow/deny/ask rules govern its calls rather than
    /// starting from scratch.
    pub fn permission(&self) -> &crate::permission::Ruleset {
        &self.permission
    }

    /// Warm-start the shape cache from approvals the operator already gave. A pair whose class
    /// does not parse is dropped rather than guessed at, so the next call of that shape asks.
    /// The caller owes the bounds; the lookup re-checks what it can, so a seed is never a licence.
    pub fn seed_shapes(&mut self, seen: impl IntoIterator<Item = (String, String)>) -> usize {
        let mut added = 0;
        for (shape, class) in seen {
            let Some(class) = ActionClass::parse(&class) else {
                continue;
            };
            if let std::collections::hash_map::Entry::Vacant(e) = self.approved_shapes.entry(shape)
            {
                e.insert(class);
                added += 1;
            }
        }
        added
    }

    pub fn grants(&self) -> &[crate::grant::Grant] {
        &self.grants
    }

    /// Tell layer A where it is standing, including whether the shell that will run a command
    /// is fixed. See [`crate::intent::ShellTrust`]: undeclared means bare command names are
    /// unresolved.
    pub fn with_surroundings(mut self, s: crate::intent::Surroundings) -> Self {
        self.surroundings = s;
        self
    }

    /// Install the authorisation trail source: the seam this crate cannot fill itself, since the
    /// tool runtime sees one call at a time and has no transcript. Until a session loop installs
    /// one the trail is `NotCollected`, and a model adjudicator refuses rather than decide blind.
    pub fn with_trail_source(
        mut self,
        f: impl Fn(&GateCall<'_>) -> crate::authorise::AuthorisationTrail + Send + Sync + 'static,
    ) -> Self {
        self.trail_source = Some(Box::new(f));
        self
    }

    /// Where the sentence this session opened with comes from. Installed by the harness, which is
    /// the layer that saw it arrive, and `None` by default: a gate nobody wired admits nothing on
    /// this ground. A closure rather than a value because a resumed session learns its brief
    /// after the gate is built, when the trail is seeded from the log.
    pub fn with_brief_source(
        mut self,
        f: impl Fn() -> Option<String> + Send + Sync + 'static,
    ) -> Self {
        self.brief = Some(std::sync::Arc::new(f));
        self
    }

    /// Where "what the agent says it is doing" comes from. Installed by the harness, the only
    /// layer holding the transcript, and `None` by default so a gate nobody wired says nothing
    /// rather than inventing a claim.
    pub fn with_agent_claim(
        mut self,
        f: impl Fn() -> Option<String> + Send + Sync + 'static,
    ) -> Self {
        self.agent_claim = Box::new(f);
        self
    }

    /// Install the guard model. Held, not switched on: `/supervise` does that, and it can only
    /// do it if this was installed when the session opened.
    pub fn with_advisor(mut self, advisor: std::sync::Arc<dyn Adjudicator>) -> Self {
        self.advisor = Some(advisor);
        self
    }

    /// Start supervised. `--supervise` on the command line; `/supervise` changes it later.
    /// Named apart from [`Gate::supervising`], which asks the question this answers: a builder
    /// and a getter sharing one name is how a caller reads the wrong one.
    pub fn start_supervised(mut self, on: bool) -> Self {
        self.supervise = on;
        self
    }

    /// Install the corpus sink. Without one every decision this gate makes is
    /// kept in `log` and lost when the process ends.
    pub fn with_corpus_sink(
        mut self,
        sink: std::sync::Arc<dyn crate::authorise::CorpusSink>,
    ) -> Self {
        // Keep the counter where the table left it. It is no longer what makes an id unique -
        // `next_id` adds the process's start instant, which a restart cannot repeat - but a resumed
        // session's numbers still begin above the rows its `INSERT OR IGNORE` already holds.
        self.seq = self.seq.max(sink.decisions_recorded(&self.session_id));
        self.corpus_sink = Some(sink);
        self
    }

    /// Whether decisions are being written anywhere durable. For the startup
    /// disclosure, which must not imply a corpus that is not being kept.
    pub fn corpus_is_kept(&self) -> bool {
        self.corpus_sink.is_some()
    }

    /// Install the denial sink. Every refusal is delivered to it at the moment it
    /// is decided, so the operator is never left inferring a decision from a task
    /// that stopped.
    pub fn with_denial_sink(mut self, sink: Box<dyn crate::authorise::DenialSink>) -> Self {
        self.denials = Some(sink);
        self
    }

    /// Emit the notice, and produce the prose the model is given. One function so the two
    /// cannot drift: the sentence the operator sees and the sentence the model sees are built
    /// from one [`crate::authorise::DenialNotice`].
    fn surface(
        &self,
        req: &AdjudicationRequest,
        decision: &AdjudicationDecision,
        outcome: &'static str,
        repeat: crate::authorise::BreakerState,
    ) -> String {
        let notice = crate::authorise::DenialNotice {
            request_id: req.id.clone(),
            session_id: req.session_id.clone(),
            turn_id: req.turn_id.clone(),
            call_id: req.call_id.clone(),
            tool: req.tool.clone(),
            summary: req.summary.clone(),
            baseline: req.baseline.clone(),
            by: decision.by.clone(),
            basis: decision.basis.clone(),
            tier: req.tier.as_str(),
            outcome,
            repeat,
            // A session opened without a store keeps no corpus row, and `/gate` reads the store.
            recorded: self.corpus_sink.is_some(),
            // Offer the remedy that exists. A refusal the HARNESS made is not one a grant can
            // lift - no adjudicator was consulted and none would be on a retry - so what helps
            // is re-issuing the command in a form the grammar can read.
            grant: if decision.by == "boundary:normaliser" {
                "Nothing was executed and nothing changed. No grant applies: the \
                 refusal is before any adjudicator and a standing permission is \
                 tested after it, so granting this changes nothing on a retry. What \
                 lifts it is re-issuing the command in a form that resolves — the \
                 reason above names each construct."
                    .to_string()
            } else if decision.by.starts_with("boundary:") {
                "Nothing was executed and nothing changed. No grant applies and no \
                 rewording does either: this is refused by the harness itself, \
                 before any adjudicator and overridable by none."
                    .to_string()
            } else if decision.by.starts_with("model") {
                // The guard decided this one and no decision is pending: an oracle's refusal is a decision in
                // its own right, so no card was raised and the remedy is the operator's grant by name.
                format!(
                    "the guard refused this one — no card was raised for it, and nothing is \
                     waiting for an answer. Nothing was executed and nothing changed. The \
                     grant that lifts it is `grant {}` ({}).",
                    req.id, req.tool
                )
            } else {
                format!(
                    "grant `{}` ({}) for this session. Nothing was executed and nothing \
                     changed.",
                    req.id, req.tool
                )
            },
        };
        // What the sink says it reached is what the model is told: the sentence about the
        // operator knowing is a claim about a screen, and only the sink holds that fact. A
        // person who decided HAS seen it, and a console operator is no head at all.
        let by_a_person = decision.by.starts_with("human:");
        let mut reached = match &self.denials {
            Some(sink) => sink.denied(&notice),
            None => crate::authorise::Reach::Nobody,
        };
        if by_a_person {
            reached = crate::authorise::Reach::OnScreen;
        }
        crate::authorise::refusal_text(&notice, reached)
    }

    /// The fail-closed gate, named so that constructing one reads as a decision.
    pub fn closed() -> Self {
        Self::new(Box::new(NoAdjudicator))
    }

    pub fn with_identity(
        mut self,
        session_id: impl Into<String>,
        agent: impl Into<String>,
    ) -> Self {
        self.session_id = session_id.into();
        self.agent = agent.into();
        self
    }

    /// What the daemon should print at startup: an operator who cannot see which adjudicator is
    /// attached cannot see that none is.
    pub fn describe(&self) -> String {
        self.adjudicator.describe()
    }

    /// Whether denials reach the operator. Feeds [`startup_disclosure_with_surfacing`].
    pub fn surfaces_denials(&self) -> bool {
        self.denials.is_some()
    }

    /// The request's id: `adj-<session>-<n>`, where `n` is this process's start instant in
    /// nanoseconds plus the gate's own count. One run of digits, because `a_siblings_card` takes
    /// everything before the last `-` for the asker and requires digits behind it; the start
    /// instant in the number, because a restarted daemon reissued `adj-<session>-0001` and head-api,
    /// which still remembers that id, read the new card as one already answered.
    fn next_id(&mut self) -> String {
        self.seq += 1;
        format!(
            "adj-{}-{}",
            self.session_id,
            letibot_metrics::start_ns() + self.seq
        )
    }

    /// The access this call is JUDGED at. A shell call is `Exec` because the tool that carries it
    /// is, whatever the program inside does, so this narrows to `Read` or `Write` from layer A's
    /// reading. Narrowing only, and only when the tool declared `Exec`; the gate is still asked.
    fn judged_access(call: &GateCall<'_>, baseline: &crate::intent::Baseline) -> Access {
        // Only a call layer A READ narrows. A tool carrying no command (an `mcp_call`) has no
        // reading to narrow on - `{read_file}` over no path - and calling that a read is how a
        // mode came to admit a call nobody had preapproved.
        let read = baseline.command.is_some() && baseline.reads_only();
        if call.access == Access::Exec && read {
            Access::Read
        } else if call.access == Access::Exec && baseline.writes_only() {
            // The class the edit path already knows how to judge; `path_is_inside` is asked of
            // the write targets, and the tier was settled by layer A before this.
            Access::Write
        } else {
            call.access
        }
    }

    /// The whole of what this gate knows about the platform, and it was handed in at open rather
    /// than probed here: a Mac's host shell answers `None` at `confine::probe`, so a test on a
    /// Linux box constructs that case by handing this gate the same `None`.
    fn has_measured_boundary(&self) -> bool {
        self.boundary.is_some()
    }

    /// Does this call run the project's own code on a host with no boundary, and what does it run?
    /// One function because a card that offers a grant the matcher refuses is the defect `Offer`
    /// exists to prevent. An unconfined host asks every time: the file changes after the answer.
    fn runs_project_code_unconfined(
        &self,
        access: Access,
        baseline: &crate::intent::Baseline,
    ) -> Option<String> {
        if access != Access::Exec || self.has_measured_boundary() {
            return None;
        }
        crate::project_code::runs_project_code(baseline)
    }

    /// The sentence refusing a `grant read` rung for a path this session already reaches, or `None`
    /// when the rung is a real widening.
    ///
    /// The rung exists because the next READ should not be a question, and a directory the session
    /// already holds is not a question answered twice: worse, a read-only bind over a writable path
    /// is an `EROFS` for every later write, which is what one card did to a session's own workspace.
    /// The question is `ViewSpec::read_grant_adds_reach` - the same one the runtime asks before it
    /// binds an answer - plus the roots that are not a bind at all: the workspace, the other names a
    /// placement gives it, the scratch, and a grant already recorded.
    ///
    /// A WIDE view is the machine, so its masks are the only thing a grant can add: refusing there
    /// on `wide` alone would take away the one grant that shows a file through
    /// `~/.config/letibot`, which every seat masks.
    fn already_reaches(&self, dir: &std::path::Path) -> Option<String> {
        let at = crate::view::key(dir);
        let measured = self.boundary.as_ref().map(|b| &b.view);
        if let Some(view) = measured.filter(|v| v.wide) {
            if !view.read_grant_adds_reach(dir) {
                return Some(format!(
                    "`{}` is already in this session's view: this session reaches the whole machine, \
                     and the one mask a read grant opens is the session's own config directory \
                     (`~/.config/letibot`), which does not hold that path. Nothing was asked",
                    dir.display()
                ));
            }
            // Behind a mask, where a grant IS reach: only a grant the record already holds can
            // still make the rung pointless.
            return self.already_granted(dir);
        }
        let mut roots: Vec<(std::path::PathBuf, &str)> = Vec::new();
        if let Some(ws) = &self.surroundings.workspace {
            roots.push((crate::view::key(std::path::Path::new(ws)), "its workspace"));
        }
        for r in &self.own_roots {
            roots.push((
                crate::view::key(r),
                "this session's own checkout, under a second name",
            ));
        }
        if let Some(s) = &self.surroundings.scratch {
            roots.push((
                crate::view::key(std::path::Path::new(s)),
                "this session's scratch directory",
            ));
        }
        for (root, what) in roots {
            // An empty root is a prefix of every path, which would refuse every rung there is.
            if !root.as_os_str().is_empty() && at.starts_with(&root) {
                return Some(format!(
                    "`{}` is already in this session's view: it is inside `{}`, {what}, which \
                     this session holds read-write, so a read there needs no card and `grant read` \
                     is not offered. Nothing was asked",
                    dir.display(),
                    root.display()
                ));
            }
        }
        // The view's own filesystems, where a grant would hide or narrow what the view keeps: `/run`
        // (the agent socket, `$HOME`, the stable mounts), `/dev` (the writable `shm`, `mqueue` and
        // `pts`), `/proc` (this command's own processes), and `/tmp` and `/var/tmp` themselves.
        if measured.is_some_and(|v| v.read_only_binds_a_fresh_filesystem(dir)) {
            return Some(format!(
                "`{}` is this session's own filesystem, not the host's: `/run`, `/dev` and `/proc` \
                 there are the session's own (its agent socket, the writable `shm`, `mqueue` and \
                 `pts`, its own process table), and `/tmp` and `/var/tmp` are its scratch. A read \
                 grant for it would add nothing and `grant read` is not offered. Nothing was asked",
                dir.display()
            ));
        }
        self.already_granted(dir)
    }

    /// The other half of [`Self::already_reaches`]: a grant the session's view record already holds
    /// covers `dir`, so there is nothing left for a rung to widen.
    fn already_granted(&self, dir: &std::path::Path) -> Option<String> {
        self.granted
            .covers(dir, crate::view::ViewAccess::Read)
            .then(|| {
                format!(
                    "`{}` is already in this session's view: a grant holds it, so `grant read` \
                     would add nothing and is not offered. Nothing was asked",
                    dir.display()
                )
            })
    }

    /// What the ladder may offer for this call - one computation for the rungs and for the note
    /// that explains an absent one. Both halves come from mechanisms that already exist rather
    /// than from a restatement of their rules.
    fn offer_for(
        &self,
        call: &GateCall<'_>,
        baseline: &crate::intent::Baseline,
        class: ActionClass,
    ) -> Offer {
        let program = grant_program(baseline);
        let derived = derived_pattern(call, baseline, &self.permission);
        // The script this call would run, when it runs exactly one and the gate read its bytes. The
        // pin is what makes a script run grantable at all: see [`crate::grant::ScriptPin`].
        let pin = crate::project_code::pinned_script(baseline, call.scripts);
        // `Err` is *a grant taken now would cover nothing*, and its own vocabulary says which
        // of the three refusals it was, in the short register a card has room for.
        let refused =
            Self::session_grant(baseline, class, &program, String::new(), pin.clone()).err();
        let note = refused.as_ref().map(|why| {
            format!(
                "not offered for the session: {}{}",
                why.short(),
                what_the_rung_is_about(baseline, why)
            )
        });
        // On a host with no boundary a call that runs the project's code offers no standing rung:
        // the durable rule outlives the session, and the file it approves is not the file that will
        // run, so the next run is a different program.
        //
        // A PIN answers that sentence for the session rung, and only for that one. The refusal's
        // reason is that nothing re-reads the file between the answer and the next call - which is
        // exactly what the digest does: the next run is the same program at these bytes or it is
        // not covered, and a rewritten script asks again. The durable rule stays withheld, because
        // it outlives the session and nothing checks the bytes when it fires; only the session rung,
        // which is checked against the file on every call, comes back.
        let unconfined =
            self.runs_project_code_unconfined(Self::judged_access(call, baseline), baseline);
        if let Some(runs) = &unconfined
            && pin.is_none()
        {
            return Offer {
                derived: None,
                program,
                session: false,
                note: Some(format!(
                    "asks every time: it runs code the agent wrote ({runs}), and this host has \
                     no boundary — a grant cannot stand in for the file that will exist by the \
                     next run"
                )),
            };
        }
        // The durable rule is the half that stays withheld: it is not re-checked at run time.
        let derived = match unconfined {
            Some(_) => None,
            None => derived,
        };
        Offer {
            derived,
            program,
            session: refused.is_none(),
            note,
        }
    }

    /// The grant an `allow_session` answer over this call would record, or why one taken now
    /// could cover nothing. Both the card and the recording site read this one answer, so the
    /// card asks the matcher rather than offering a rung on a rule of its own.
    fn session_grant(
        baseline: &crate::intent::Baseline,
        class: ActionClass,
        program: &str,
        why: String,
        script: Option<crate::grant::ScriptPin>,
    ) -> Result<crate::grant::Grant, crate::grant::NotCovered> {
        let grant = crate::grant::Grant {
            written: crate::grant::Written::Enumerated {
                patterns: vec![match &script {
                    Some(p) => format!("{program} {} ({class})", p.path),
                    None => format!("{program} ({class})"),
                }],
            },
            coverage: vec![crate::grant::Coverage {
                program: program.to_string(),
                class,
                intents: baseline.intents.clone(),
                script: script.clone(),
            }],
            why,
        };
        grant.covers(
            &baseline.tier,
            baseline.resolved,
            program,
            class,
            &baseline.intents,
            script.as_ref(),
        )?;
        Ok(grant)
    }

    /// Layer A's deterministic reading of this call, before any adjudicator. A `command`
    /// argument is normalised through the grammar; anything else is read as path arguments, so
    /// the flow rule applies to `read` exactly as it applies to `cat`.
    pub fn baseline_for(&self, call: &GateCall<'_>) -> crate::intent::Baseline {
        let here = self.surroundings_here();
        if let Some(cmd) = call.args.get("command").and_then(|v| v.as_str()) {
            // The scripts this command will run travel with it, because the runtime already
            // read them through the backend for the brief. Handing layer A the same bytes is
            // what stops the classifier and the oracle disagreeing about one file.
            return crate::intent::Baseline::of_command_with(cmd, &here, call.scripts);
        }
        let paths: Vec<&str> = call
            .args
            .as_object()
            .map(|o| {
                o.iter()
                    .filter(|(k, _)| {
                        matches!(
                            k.as_str(),
                            "path" | "paths" | "file" | "src" | "dest" | "to" | "from"
                        )
                    })
                    .filter_map(|(_, v)| v.as_str())
                    .collect()
            })
            .unwrap_or_default();
        crate::intent::Baseline::of_paths(
            paths,
            call.access == Access::Write,
            // A read tool returns the bytes it read, which is the transcript edge.
            call.access == Access::Read,
            &here,
        )
    }

    /// Layer A's surroundings for one call: the session's own, plus the roots the operator
    /// granted writable, read now. A grant IS what makes a folder a workspace to layer A, so a
    /// copy taken at open would judge a delete where the session is no longer allowed.
    fn surroundings_here(&self) -> crate::intent::Surroundings {
        let mut here = self.surroundings.clone();
        here.granted = self
            .granted
            .writable()
            .iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect();
        here
    }

    /// Whether the call's own `path` lands in a root the operator granted, at the access it asks
    /// for: a read-only grant answers a read and not a write, so a `write` into one still lands
    /// outside the workspace and the stage that answers it has to say so.
    fn grant_covers(&self, call: &GateCall<'_>) -> bool {
        let access = match call.access {
            Access::Read => crate::view::ViewAccess::Read,
            _ => crate::view::ViewAccess::Write,
        };
        call.args
            .get("path")
            .and_then(|v| v.as_str())
            .is_some_and(|p| self.granted.covers(std::path::Path::new(p), access))
    }

    /// Layer A's reading of this call with the `adjudicate_` floor merged into it: the one place a
    /// floor may change anything, and the reading every card and every decision is built from. The
    /// second half is the line a card carries when a layer answered - `None` when none did.
    fn reading_for(&self, call: &GateCall<'_>) -> (crate::intent::Baseline, Option<String>) {
        let mut baseline = self.baseline_for(call);
        let Some(hook) = self.floor.as_ref() else {
            return (baseline, None);
        };
        match hook.floor(&floor_action(call, &baseline, &self.mode)) {
            Floored::Pass => (baseline, None),
            Floored::Raised { intents, floor, by } => {
                let named = if intents.is_empty() {
                    String::new()
                } else {
                    format!(" for {}", intents.join(", "))
                };
                let why = format!(
                    "the `adjudicate_` layer `{by}` floors this call at `{}`{named}",
                    floor.as_str()
                );
                // `strictest`, never the floor's own word: a layer answering `auto` over a call
                // layer A already found disclosing must leave it disclosing.
                baseline.tier = baseline
                    .tier
                    .clone()
                    .strictest(floor_tier(floor, why.clone()));
                (baseline, Some(why))
            }
            Floored::Trapped { by, why } => {
                let said = format!(
                    "the `adjudicate_` layer `{by}` could not answer ({why}). A floor that cannot \
                     answer refuses what it guards rather than passing it, so this call is at the \
                     strictest tier"
                );
                baseline.tier = baseline.tier.clone().strictest(Tier::Blocked {
                    rule: FlowRule::FloorRefused,
                    evidence: said.clone(),
                });
                (baseline, Some(said))
            }
        }
    }

    /// The request one call produces. Public because the head and the tests both want to see a
    /// request without a decision having been made about it.
    pub fn request_for(&mut self, call: &GateCall<'_>) -> AdjudicationRequest {
        let (baseline, floor) = self.reading_for(call);
        self.request_from(call, &baseline, floor)
    }

    fn request_from(
        &mut self,
        call: &GateCall<'_>,
        baseline: &crate::intent::Baseline,
        floor: Option<String>,
    ) -> AdjudicationRequest {
        let network = call.access == Access::Network;
        // What this call is about, for a human deciding in one line. A path for a file tool;
        // for a network tool there is none, and naming the absence would describe the request
        // by what it is not.
        let target = target_of(call.args);
        // A folder the operator granted is a workspace for the class too: it is where the
        // session was told it may work, so a write there is the project's own work and not a
        // reach across the host.
        let inside = call.path_is_inside() || self.grant_covers(call);
        // Reversibility is a fact about the target, and the runtime stats it before asking.
        // `None` - no path argument at all - counts as reversible: claiming otherwise would be
        // a stronger statement than the evidence supports.
        let creates = call.target_exists == Some(false);
        // The class is the work's, not the vehicle's. `baseline` is the same reading the facts
        // and the intents come from, so the class, the headline and the intents cannot disagree
        // about what this call is.
        let access = Self::judged_access(call, baseline);
        let class = if network {
            ActionClass::external(access, Cost::Free)
        } else {
            ActionClass::host(access, inside, creates)
        };
        let digest = crate::events::payload_digest(&call.args.to_string());
        let mut facts = if network {
            vec![
                format!(
                    "workspace: {} — and this call does not touch it",
                    call.workspace
                ),
                "this call LEAVES THE BOX: it reaches a third party, who learns that \
                 somebody here asked"
                    .to_string(),
                "a request that has been sent cannot be recalled, which is why the class \
                 says irreversible even for a read"
                    .to_string(),
                "what comes back is text this harness did not write, and it enters the \
                 model's context"
                    .to_string(),
            ]
        } else {
            let mut f = vec![match &self.host {
                Some(host) => format!("workspace: {} (on {host})", call.workspace),
                None => format!("workspace: {}", call.workspace),
            }];
            // A call with no path argument is judged on what it DOES. `path_is_inside` answers
            // `true` when the key is absent, so printing the fact unconditionally asserted that
            // a path nobody named was inside the workspace. The guard is its own first line.
            let names_a_path = call
                .args
                .get("path")
                .and_then(|v| v.as_str())
                .is_some_and(|p| !p.trim().is_empty());
            if names_a_path {
                f.push(format!(
                    "the path is {} the session's workspace",
                    if inside { "inside" } else { "OUTSIDE" }
                ));
            } else {
                f.push(
                    "this call names no path, so it is judged on what it DOES rather \
                     than on where it points"
                        .to_string(),
                );
            }
            // The fact about the boundary is the measured one: a boundary that bounds this
            // call, one that was wanted and could not be built (with its reason), or no
            // question asked at all.
            f.push(match (&self.boundary, &self.boundary_refusal) {
                (Some(b), _) => format!(
                    "this call runs INSIDE a measured boundary on the host that owns these \
                     files: {}. A path outside that view is ABSENT from it — not denied, not \
                     there — so what the command cannot see, it cannot leak either{}",
                    b.view.summary().replace('\n', "; "),
                    if b.egress.allowed() {
                        "; the network namespace is the host's, by the session's own rule"
                    } else {
                        "; it has no network at all"
                    }
                ),
                (None, Some(why)) => format!(
                    "the host filesystem is NOT sandboxed for this call, and confinement was \
                     asked for and refused — {why}"
                ),
                (None, None) => {
                    "the host filesystem is not sandboxed; a confinement boundary arrives with \
                     firecode"
                        .to_string()
                }
            });
            f
        };
        if creates && !network {
            facts.push(
                "this creates a file that does not exist, so there is nothing to restore".into(),
            );
        }
        if let Some(op) = call.args.get("op").and_then(|v| v.as_str()) {
            // A tool that dispatches on an op is one tool to the gate and ten actions to
            // whoever decides. The op goes in the facts because the class cannot carry it, and
            // a person reading `github` alone cannot tell a listing from a merge.
            facts.push(format!("operation: `{op}`"));
        }
        // The floor's own sentence, when a layer raised this call: whoever decides is owed the
        // reason the tier is not layer A's, since a card that asks with no visible reason reads as
        // the gate's own opinion.
        if let Some(floor) = floor {
            facts.push(floor);
        }
        // The key the row will be recorded under, computed from the parts this function has,
        // so the history in the brief and the history the next call reads back are keyed the
        // same. The rows are read here, at decision time.
        let direction = crate::authorise::TaskDirection::of_parts(call.name, baseline, class.scope);
        let prior = Self::prior_answers(&self.log, &direction.key(), turn_seq(call.turn_id));
        // What the ladder may offer, computed once for both halves of the card: the rungs and
        // the note that explains a missing one are the same fact, and computing it twice is two
        // chances for a card to say a rung was left off while offering it.
        let offer = self.offer_for(call, baseline, class);
        // The directory this card can offer to READ instead of the command: every construct in it
        // only reads and they all name one place, and the point keeps session grants at all - this
        // rung IS one, and a point whose grants are `Once` would offer a button its effect is
        // dropped for. Then the rung itself, and the sentence that refuses it: a directory the
        // session already reaches is refused HERE, at ask time, because an offer to grant what the
        // session already has is a button whose only effect on it is `EROFS`.
        let read_target = (self.mode.grants == crate::mode::GrantScope::Session)
            .then(|| read_grant_dir(baseline, self.surroundings.home.as_deref()))
            .flatten();
        let read_refusal = read_target
            .as_ref()
            .and_then(|dir| self.already_reaches(dir));
        let read_rung = read_target.filter(|_| read_refusal.is_none());
        AdjudicationRequest {
            id: self.next_id(),
            session_id: self.session_id.clone(),
            turn_id: call.turn_id.to_string(),
            call_id: call.call_id.to_string(),
            agent: self.agent.clone(),
            tool: call.name.to_string(),
            class,
            prior,
            examples: Self::operator_examples(&self.log, turn_seq(call.turn_id)),
            brief_variant: crate::authorise::BriefVariant::AskedForIt,
            agent_claim: (self.agent_claim)(),
            reading: Some(baseline.clone()),
            shape: shape_of(baseline),
            // Filled by `SupervisedAdjudicator` between the model's answer and the
            // person's, and by nothing else. The gate does not consult a model on
            // its own.
            advice: None,
            // The headline names the access the call is JUDGED at, so a shell that
            // only reads says `read access` rather than `exec access` over a list of
            // intents that already said read.
            summary: format!(
                "`{}` wants {} access to `{target}`",
                call.name,
                access.as_str()
            ),
            target: target.clone(),
            arguments: call.args.clone(),
            arguments_digest: digest,
            boundary_facts: facts,
            scripts: call.scripts.to_vec(),
            preview: call.preview.to_vec(),
            kind: RequestKind::Permission,
            // Offer only what the gate will honour: the recording site requires a tier that is
            // not `AlwaysAsk` and a point that grants for the session, and every narrowing here
            // moves with them, or an operator is shown a button whose effect is dropped.
            options: {
                // One computation, and every rung reads it: `derived` is what *Always allow*
                // would write, `session` is whether a grant taken now could cover a later call,
                // and `note` says why whichever is missing is missing. The point's own `grants`
                // is the last word on the session rung, which is why it is the builder's.
                if matches!(baseline.tier, Tier::AlwaysAsk { .. }) {
                    always_ask_options()
                } else {
                    let mut out = options(&offer, self.mode.grants);
                    // Narrowest first, right after `allow_once` and above "allow the class": a
                    // directory is a smaller answer than a program, and one that lasts longer than
                    // one call. Nothing else in the ladder moves.
                    if let Some(dir) = &read_rung {
                        out.splice(1..1, read_grant_rungs(dir));
                    }
                    out
                }
            },
            // `None` when nothing was left off, so a complete ladder says nothing rather than
            // saying "nothing".
            options_note: {
                let said = offer.note_line().map(str::to_string);
                // What the read rung would do, or - when it is not offered because there is
                // nothing left for it to widen - the sentence that says the session already
                // reaches the directory.
                let more = match (&read_rung, &read_refusal) {
                    (Some(_), _) => Some(READ_GRANT_NOTE.to_string()),
                    (None, Some(why)) => Some(why.clone()),
                    (None, None) => None,
                };
                match (said, more) {
                    (Some(a), Some(b)) => Some(format!("{a} · {b}")),
                    (a, b) => a.or(b),
                }
            },
            // `Deny` for a permission, and `AgentDecides` only for a question. Nothing here is
            // a question yet.
            on_timeout: OnTimeout::Deny,
            // Layer A's, never the caller's.
            tier: baseline.tier.clone(),
            // Layer A's, never the caller's, and carried rather than read off the verdict:
            // an unresolvable construct is a widened scope rather than a `NotRun`. See
            // `AuthorisationRequest::resolved`.
            resolved: baseline.resolved,
            baseline: baseline.summary(),
            trail: match &self.trail_source {
                Some(f) => f(call),
                None => crate::authorise::AuthorisationTrail::default(),
            },
        }
    }

    /// A standing rule settled this call; ask the model anyway and mark the row. Every caller
    /// has already decided by the time this runs, so nothing read here changes the outcome - an
    /// oracle that disagrees is recorded disagreeing. Off at every point but `supervised`.
    fn advise_on_a_settled_call(&mut self, req: &AdjudicationRequest, why: String) {
        // An unasked call consults no model, even here: a look a plugin declared is polled on a
        // watch's clock, and an inference per firing on somebody's `exec` look is a cost nobody
        // chose.
        if self.unasked {
            return;
        }
        self.advice = self.ask_the_advisor(req);
        if self.advice.is_some() {
            self.standing = Some(why);
        }
    }

    /// The guard model's verdict on this call, or `None` when supervision is off or no advisor
    /// is installed. One function so "is the model consulted" has one answer, and a path that
    /// forgets to call it records no verdict rather than half-supervising.
    fn ask_the_advisor(&self, req: &AdjudicationRequest) -> Option<ModelAdvice> {
        if !self.supervise {
            return None;
        }
        let advisor = self.advisor.as_ref()?;
        // Its verdict, never its decision: `decide` is called for the answer and the
        // outcome is thrown away. Nothing downstream reads this to admit anything.
        let d = advisor.decide(req);
        advisor.last_advice().or(Some(ModelAdvice {
            // An advisor that does not report its own advice cannot say whether an
            // oracle was asked, and assuming one was is the assumption `consulted`
            // exists to refuse.
            consulted: false,
            would: "unavailable",
            by: d.by,
            basis: d.basis,
            cites: Vec::new(),
            latency_ms: d.latency_ms,
            // No oracle reported an advice, so there is no reading to label: `None` for the
            // same reason `consulted` is `false`, since a `kind` here would be a reading of a
            // reply that does not exist.
            unsure: None,
        }))
    }

    /// Whether the guard was asked and nothing came back: a refused connection, a timeout, a body
    /// nothing could read. Not an unsure verdict, which is the model's answer, and not a decision
    /// reached without consulting anybody; the daemon's `guard_via` reads the same fact to route.
    fn the_guard_did_not_answer(&self) -> bool {
        self.advice.as_ref().is_some_and(|a| {
            a.consulted && a.unsure == Some(crate::authorise::UnsureKind::Unreadable)
        }) && self
            .advisor
            .as_ref()
            .is_none_or(|a| a.last_reply().is_none())
    }

    /// What the oracle was shown and what it answered, from whichever adjudicator actually
    /// consulted one: the advisor when it was put to this call, else the decider when that is
    /// itself a model, and nothing otherwise, because a card is not an oracle's input.
    fn file_exchange(&mut self) {
        let asked = self.advice.as_ref().is_some_and(|a| a.consulted);
        let decided = self.adjudicator.last_advice().is_some_and(|a| a.consulted);
        let source: Option<&dyn Adjudicator> = if asked {
            self.advisor.as_deref()
        } else if decided {
            Some(self.adjudicator.as_ref())
        } else {
            None
        };
        self.shown = source.and_then(|a| a.last_brief());
        self.reply = source.and_then(|a| a.last_reply());
    }

    fn record(
        &mut self,
        request: AdjudicationRequest,
        decision: AdjudicationDecision,
        effect: &'static str,
        direction: String,
    ) {
        let shown = self.shown.take();
        // The other half of the exchange, taken beside `shown` and from the same
        // adjudicator, so the two cannot describe different calls.
        let reply = self.reply.take();
        // An admitted contact makes the host seen: the always-ask rule is about an UNSEEN host,
        // and nothing called `saw_host`, so every contact was a first contact and the asks never
        // tapered. Recorded here, where every decision passes, and only for an admit.
        if effect == "admit"
            && let Some(b) = request.reading.as_ref()
        {
            for r in &b.regions {
                if let crate::intent::Region::Remote(h) = r {
                    self.surroundings.saw_host(h.clone());
                }
            }
        }
        // Asked is read off who decided, not off the adjudicator's name: a human adjudicator
        // that timed out asked nobody, and a model that escalated did. `by` records which.
        let asked = decision.by.starts_with("human");
        let mode = self.mode.name.to_string();
        let advice = self.advice.take();
        let standing = self.standing.take();
        // At `supervised` the label is already in hand, so it is written now: they just
        // answered this call with the model's verdict in front of them, and re-ruling it from a
        // list afterwards would ask the same question twice. No advice, no label.
        // A row the shadow settled has no operator answer to label it, so it never counts as
        // agreement with itself.
        let shadow = decision.by.starts_with(crate::grant_ledger::SHADOW_BY);
        let operator = match (&advice, asked, &standing) {
            _ if shadow => None,
            // No label without a verdict: `consulted` is false whenever a model adjudicator
            // answered without asking a model, and agreeing with a short-circuit is agreeing
            // with nothing.
            (Some(a), _, _) if !a.consulted => None,
            (Some(a), true, _) => Some(agreement(a, effect, String::new())),
            (Some(a), false, Some(why)) => Some(agreement(
                a,
                effect,
                format!("standing decision, not a fresh answer: {why}"),
            )),
            _ => None,
        };
        self.log.push(AdjudicationRow {
            request,
            decision,
            effect,
            operator,
            shown,
            reply,
            advice,
            direction,
            mode,
            asked,
            remembered_shape: std::mem::take(&mut self.shape_remembered),
            ownership: self.owned.take(),
        });
        // Write through immediately, not at shutdown: a daemon that is killed is the
        // ordinary end of a session, and a corpus flushed on a clean exit is a corpus
        // that keeps exactly the runs nothing went wrong in.
        if let Some(sink) = &self.corpus_sink {
            // `last` is the row just pushed; building a second one would be a second
            // chance to diverge from what the log holds.
            sink.decided(&self.log[self.log.len() - 1].corpus());
        }
    }

    /// The last few calls this operator answered themselves, newest first. Not filtered to the
    /// shape being decided - the point is what this person is like - and bounded because a brief
    /// is a prompt. Only rows a human answered: a mode's admit is not theirs.
    fn operator_examples(
        log: &[AdjudicationRow],
        now_turn: Option<u64>,
    ) -> Vec<crate::authorise::DecisionExample> {
        const MAX: usize = 6;
        let mut out: Vec<crate::authorise::DecisionExample> = Vec::new();
        for row in log.iter().rev() {
            if !row.decision.by.starts_with("human") {
                continue;
            }
            out.push(crate::authorise::DecisionExample {
                // What was decided, not how layer A read it: six examples of `request.baseline`
                // rendered as six copies of one sentence. Still not the raw arguments - the rule
                // that keeps a command out of the brief keeps it out of here.
                action: format!("{} {}", row.request.tool, row.request.target),
                verdict: if row.effect == "admit" {
                    "allowed"
                } else {
                    "refused"
                },
                turns_ago: match (now_turn, turn_seq(&row.request.turn_id)) {
                    (Some(n), Some(t)) => Some(n.saturating_sub(t)),
                    _ => None,
                },
            });
            if out.len() >= MAX {
                break;
            }
        }
        out
    }

    /// The audit rows read back: every prior row in the same task direction, aggregated by the
    /// gate's effect, oldest first. Shown to the decision and never substituted for it, and
    /// denials are history too - the filter is the direction, never the outcome.
    fn prior_answers(
        log: &[AdjudicationRow],
        key: &str,
        now_turn: Option<u64>,
    ) -> Vec<PriorAnswer> {
        let mut out: Vec<PriorAnswer> = Vec::new();
        // A HUMAN's answers, never the gate's own: an admit by the mode, the permission ruleset
        // or the oracle itself would come back as "admit - 3 time(s)" on the next call of that
        // shape, which is a ratchet. Only what a person decided is evidence.
        for row in log
            .iter()
            .filter(|r| r.direction == key && r.decision.by.starts_with("human"))
        {
            let ago = match (now_turn, turn_seq(&row.request.turn_id)) {
                (Some(n), Some(t)) => Some(n.saturating_sub(t)),
                _ => None,
            };
            match out.iter_mut().find(|p| p.effect == row.effect) {
                Some(p) => {
                    p.count += 1;
                    // Rows are appended in decision order, so the last one seen in
                    // this effect is the most recent.
                    p.latest_turns_ago = ago;
                }
                None => out.push(PriorAnswer {
                    effect: row.effect,
                    count: 1,
                    latest_turns_ago: ago,
                    first_turns_ago: ago,
                }),
            }
        }
        out
    }

    /// Record what the operator did with a decision that had already been made: a denial they
    /// can see is one they can lift, and the lift is the labelled example. Never overwrites the
    /// verdict, and answers whether the row was found.
    pub fn record_override(
        &mut self,
        request_id: &str,
        what: crate::authorise::OperatorOverride,
    ) -> bool {
        let Some(row) = self.log.iter_mut().find(|r| r.request.id == request_id) else {
            return false;
        };
        // A grant lifts the breaker for that direction too: a human answered, which is
        // the only thing that closes an open one.
        let key = row.direction.clone();
        let granted = matches!(what, crate::authorise::OperatorOverride::Granted { .. });
        row.operator = Some(what.clone());
        if let Some(sink) = &self.corpus_sink {
            sink.ruled(request_id, &what);
        }
        // A grant lifts the breaker for that direction: a human answered, and that is
        // the only thing that closes an open one.
        if granted {
            self.breaker.reset_key(&key);
        }
        true
    }

    /// Every row that is a labelled disagreement: the corpus a fine-tune is for.
    pub fn corpus(&self) -> Vec<crate::authorise::CorpusRow> {
        self.log.iter().map(AdjudicationRow::corpus).collect()
    }

    /// Layer A's reading of a view ask, placed by this gate's surroundings like any call's path.
    /// The tier is [`crate::intent::view_tier`]'s, so a secret store never reaches a model.
    fn view_reading(
        &self,
        path: &std::path::Path,
        access: crate::view::ViewAccess,
    ) -> crate::intent::Baseline {
        let p = path.display().to_string();
        let mut b = crate::intent::Baseline::of_paths(
            [p.as_str()],
            access == crate::view::ViewAccess::Write,
            false,
            &self.surroundings,
        );
        b.tier = crate::intent::view_tier(&p, &self.surroundings);
        b
    }

    /// The asker's trail at the moment of a view ask. The harness's source reads the transcript and
    /// not the call, so a path-shaped call is enough to collect it.
    fn trail_for_view(
        &self,
        tool: &str,
        path: &std::path::Path,
    ) -> crate::authorise::AuthorisationTrail {
        let Some(f) = &self.trail_source else {
            return crate::authorise::AuthorisationTrail::default();
        };
        let args = serde_json::json!({ "path": path.display().to_string() });
        f(&GateCall {
            name: tool,
            access: Access::Read,
            args: &args,
            turn_id: "",
            call_id: "",
            workspace: "",
            target_exists: None,
            scripts: &[],
            preview: &[],
        })
    }

    /// The card itself, written once: a view ask is one question whether or not the tree's
    /// record had to be consulted first.
    fn ask_to_see(
        &mut self,
        path: &std::path::Path,
        tool: &str,
        access: crate::view::ViewAccess,
    ) -> crate::runtime::ViewGrant {
        use crate::runtime::ViewGrant;
        use crate::view::ViewAccess;
        if self.adjudicator.describe().starts_with("none") {
            return ViewGrant::NotAsked;
        }
        // Whose call it is, beside the path: a subagent's card is drawn at the tree's root, where
        // nobody sees the child that asked.
        let (summary, baseline, first_fact) = match (&self.asker, access) {
            (Some(who), ViewAccess::Read) => (
                format!(
                    "`{tool}`, asked by subagent `{who}`, named `{}`, which is outside this \
                     session's filesystem view",
                    path.display()
                ),
                format!("a path outside the view: {}", path.display()),
                format!(
                    "the command saw `{}` as absent — that was the boundary, not an answer about whether anything is there",
                    path.display()
                ),
            ),
            (Some(who), ViewAccess::Write) => (
                format!(
                    "`{tool}`, asked by subagent `{who}`, could not write `{}`, which this \
                     session's view holds read-only",
                    path.display()
                ),
                format!("a write below a read-only grant: {}", path.display()),
                format!(
                    "`{}` is inside this session's view and bound READ-ONLY there, so the write was refused by the boundary",
                    path.display()
                ),
            ),
            (None, ViewAccess::Read) => (
                format!(
                    "`{tool}` named `{}`, which is outside this session's filesystem view",
                    path.display()
                ),
                format!("a path outside the view: {}", path.display()),
                format!(
                    "the command saw `{}` as absent — that was the boundary, not an answer about whether anything is there",
                    path.display()
                ),
            ),
            (None, ViewAccess::Write) => (
                format!(
                    "`{tool}` could not write `{}`, which this session's view holds read-only",
                    path.display()
                ),
                format!("a write below a read-only grant: {}", path.display()),
                format!(
                    "`{}` is inside this session's view and bound READ-ONLY there, so the write was refused by the boundary",
                    path.display()
                ),
            ),
        };
        let reading = self.view_reading(path, access);
        // The tree the path sits in, offered beside the path: the worktree's root when it is in one,
        // else the nearest existing parent. Absent when there is none to offer.
        let folder = crate::view::folder_for(path);
        let req = AdjudicationRequest {
            id: self.next_id(),
            session_id: self.session_id.clone(),
            turn_id: String::new(),
            call_id: String::new(),
            agent: self.agent.clone(),
            tool: tool.to_string(),
            target: path.display().to_string(),
            class: ActionClass::host(
                match access {
                    ViewAccess::Read => Access::Read,
                    ViewAccess::Write => Access::Write,
                },
                false,
                false,
            ),
            prior: Vec::new(),
            // A path is not a tool call, so this session's record of tool calls is
            // not evidence about it; an empty list here says exactly that.
            examples: Vec::new(),
            brief_variant: crate::authorise::BriefVariant::AskedForIt,
            agent_claim: None,
            reading: Some(reading.clone()),
            shape: None,
            advice: None,
            summary,
            arguments: serde_json::json!({ "path": path.display().to_string() }),
            arguments_digest: String::new(),
            // A view grant is about showing the operator something, not about
            // running a program: there is no command and so no script.
            scripts: Vec::new(),
            preview: Vec::new(),
            boundary_facts: vec![
                first_fact,
                "granting it binds the real host path into this session's mount namespace for the rest of the session, and a readable path is readable INTO THE TRANSCRIPT"
                    .to_string(),
                "the command that hit this has already run; granting does not re-run it".to_string(),
            ],
            kind: RequestKind::Permission,
            options: view_grant_options(access, folder.as_deref()),
            // A view grant is offered as it always was: it is a fact about the session's
            // filesystem view rather than about a command's class, and nothing here is
            // left off the ladder.
            options_note: None,
            on_timeout: OnTimeout::Deny,
            tier: reading.tier.clone(),
            resolved: true,
            baseline,
            trail: self.trail_for_view(tool, path),
        };
        let direction = crate::authorise::TaskDirection::of_parts(tool, &reading, req.class.scope);
        self.advice = None;
        self.standing = None;
        let d = match self.view_by_model(&req) {
            Some(d) => d,
            None => self.adjudicator.decide(&req),
        };
        self.file_exchange();
        if self.advice.is_none() {
            self.advice = self.adjudicator.last_advice();
        }
        self.view_grant_at = d.grant_at;
        self.view_by = (d.by.clone(), d.basis.clone());
        self.view_answered_by = Some(d.by.clone());
        // Which root the answer grants: the folder when the operator took that rung, else the path
        // the card was raised for. Read off the option the answer names, so a head cannot widen a
        // tree by picking an id the card did not offer.
        self.view_root = match &d.outcome {
            DecisionOutcome::Selected { option_id } if folder_rung(option_id).is_some() => folder,
            _ => None,
        };
        let answer = self.view_answer(&d);
        // Recorded like any decision, so a view ask is a corpus row a replay can label, and
        // counted like one: the same refused path asked for three turns running is the loop the
        // breaker exists to stop.
        let effect = match answer {
            ViewGrant::Granted { .. } => {
                self.breaker.admitted(&direction);
                "admit"
            }
            ViewGrant::Refused(_) => {
                self.breaker.refused(&direction, &d.by);
                "refuse"
            }
            _ => "refuse",
        };
        self.record(req, d, effect, direction.key());
        answer
    }

    /// At a point the model decides, its advisor answers a may-approve view ask first. Its allow
    /// is the decision; anything else goes to the person with the advice beside it. A WRITE ask is
    /// never the model's: every rung here is a grant for the rest of the session, and the read rung
    /// it may pick would not answer a write.
    fn view_by_model(&mut self, req: &AdjudicationRequest) -> Option<AdjudicationDecision> {
        if self.mode.decider != crate::mode::Decider::Model
            || !matches!(req.tier, Tier::MayApprove)
            || req.class.access != Access::Read
            || self.unasked
        {
            return None;
        }
        let advisor = self.advisor.clone()?;
        let d = advisor.decide(req);
        self.advice = advisor.last_advice();
        let admits = self.advice.as_ref().is_some_and(|a| a.consulted)
            && matches!(&d.outcome, DecisionOutcome::Selected { option_id } if option_id == "allow_once");
        admits.then_some(d)
    }

    /// A view ask's decision, as the grant it amounts to. The four granting rungs are one function
    /// apart: two name the path and two the folder above it, and both pairs read-and-write or read.
    fn view_answer(&self, d: &AdjudicationDecision) -> crate::runtime::ViewGrant {
        use crate::runtime::ViewGrant;
        match &d.outcome {
            // An oracle answers in the call vocabulary: its `allow_once` is the read-only rung,
            // never the write one, which only a person picks.
            DecisionOutcome::Selected { option_id }
                if folder_rung(option_id) == Some(false)
                    || option_id == "grant_ro"
                    || option_id == "allow_once" =>
            {
                ViewGrant::Granted { writable: false }
            }
            DecisionOutcome::Selected { option_id }
                if folder_rung(option_id) == Some(true) || option_id == "grant_rw" =>
            {
                ViewGrant::Granted { writable: true }
            }
            DecisionOutcome::Selected { .. } => ViewGrant::Refused(d.basis.clone()),
            // A deadline is not an answer, and neither is an adjudicator that could
            // not be reached. Both are "nobody decided", which is what the caller
            // has to be told so it does not report a refusal.
            _ => ViewGrant::NotAsked,
        }
    }
}

impl Gate for AdjudicatedGate {
    /// The ladder, stopped where a card would be raised. The same body as [`Gate::admit`] with
    /// the adjudicator, the guard model and the circuit breaker switched off, so a look a plugin
    /// declared can never block on a head or close the session's gate to its own model. Standing
    /// answers are for calls that ask, and none of them reaches a call that may not.
    fn admit_unasked(&mut self, call: &GateCall<'_>) -> GateDecision {
        let breaker = std::mem::take(&mut self.breaker);
        self.unasked = true;
        let decision = self.admit(call);
        self.unasked = false;
        self.breaker = breaker;
        decision
    }

    /// The one door a call on the session's own resource takes. The fact is held for the length
    /// of the decision as [`Self::admit_unasked`] holds its own, and the gate's lock is taken
    /// across both, so one call never reads another's.
    fn admit_own(&mut self, call: &GateCall<'_>) -> GateDecision {
        self.own_resource = true;
        // Cleared whichever way the decision ends: a panic that left it set would read the next
        // ordinary call as the session's own, which is the fail-open direction.
        let decision = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.admit(call)));
        self.own_resource = false;
        decision.unwrap_or_else(|panic| std::panic::resume_unwind(panic))
    }

    /// How this session stands, for the `on_tool_call` hook: the mode's own word and the session
    /// id. Read from here because the mode is this gate's field and it moves at runtime, so a
    /// copy elsewhere would be a second answer.
    fn standing(&mut self) -> crate::runtime::Standing {
        crate::runtime::Standing {
            session: self.session_id.clone(),
            mode: self.mode.name.to_string(),
        }
    }
    /// The question the boundary could not ask. A real adjudication, so it lands in the corpus
    /// beside every other decision, but not a tool call: nothing runs, the subject is a path and
    /// the answer widens a view. `NotAsked` when there is nobody to ask, never a refusal.
    ///
    /// Under that: the tree's grant record answers first. A path a grant already covers raises no
    /// card at all, and a path with a card already up waits for that card's answer instead of
    /// putting the same question to somebody twice.
    fn grant_view(
        &mut self,
        path: &std::path::Path,
        tool: &str,
        access: crate::view::ViewAccess,
    ) -> crate::runtime::ViewGrant {
        use crate::runtime::ViewGrant;
        use crate::view::{Answer, Claim, ViewAccess};
        self.refresh_grants();
        // At the door a view opens: a point that admits everything covers a path outside
        // this session's bind too - the word that opened the box was not scoped to one directory.
        // The claim settles by the mode rather than by a card, and nothing is kept in the ledger
        // for it: the point is the reason, it is revocable only by moving the point, and a row
        // here would read later as a grant somebody made.
        let writable_bind = matches!(access, ViewAccess::Write);
        let Some(view) = self.view.clone() else {
            if self.mode.admits_everything() {
                return ViewGrant::Granted {
                    writable: writable_bind,
                };
            }
            let answer = self.ask_to_see(path, tool, access);
            let at = self.view_root.clone().unwrap_or_else(|| path.to_path_buf());
            self.keep_view(&at, &answer);
            return answer;
        };
        match view.claim(path, access) {
            Claim::Covered { writable } => ViewGrant::Covered { writable },
            // A sibling is asking about this same path: one card, and its answer releases both.
            Claim::Shares(open) => match open.wait(crate::view::SHARED_ASK_WAIT) {
                Some(Answer::Granted { writable, .. }) => ViewGrant::Covered { writable },
                Some(Answer::Refused(why)) => ViewGrant::Refused(why),
                // Nobody answered within the wait, which is not a denial: the caller has to be
                // told that nobody decided rather than that this was refused.
                Some(Answer::Nobody) | None => ViewGrant::NotAsked,
            },
            Claim::Raises(raised) => {
                if self.mode.admits_everything() {
                    view.settle(
                        raised,
                        Answer::Granted {
                            writable: writable_bind,
                            at: None,
                        },
                    );
                    return ViewGrant::Granted {
                        writable: writable_bind,
                    };
                }
                let answer = self.ask_to_see(path, tool, access);
                // The root the answer grants: the folder when the operator took that rung, so the
                // record and the ledger name what was granted rather than the file that asked.
                let at = self.view_root.clone().unwrap_or_else(|| path.to_path_buf());
                view.settle(
                    raised,
                    match &answer {
                        ViewGrant::Granted { writable } => Answer::Granted {
                            writable: *writable,
                            at: self.view_root.clone(),
                        },
                        ViewGrant::Refused(why) => Answer::Refused(why.clone()),
                        _ => Answer::Nobody,
                    },
                );
                self.keep_view(&at, &answer);
                answer
            }
        }
    }

    fn view_answered_by(&self) -> Option<String> {
        self.view_answered_by.clone()
    }

    fn view_granted_root(&self) -> Option<std::path::PathBuf> {
        self.view_root.clone()
    }

    /// The directory a permission card's `grant read` answer granted, and why. Taken, not read: it
    /// is the runtime's to bind once, into the view of the call it was answered for.
    fn read_grant_taken(&mut self) -> Option<(std::path::PathBuf, String)> {
        self.read_granted.take()
    }

    /// A path this session's own command created. Recorded like a granted path, so a later ask
    /// about it - from this session or a sibling - raises no card - and kept in the ledger under
    /// the session tree's scope, which is what makes it the children's too.
    fn own_created(&mut self, path: &std::path::Path) {
        if let Some(view) = &self.view {
            view.record(path, true);
        }
        self.keep_grant(
            crate::grant_ledger::Kept::View {
                path: crate::view::key(path),
                writable: true,
            },
            Some(crate::grant_ledger::GrantAt::Session),
            "a place this session's own command created, so it is the session's work and not a widening: nothing was asked for, and nothing outside it moved",
            "the rule, not a person",
        );
    }

    fn view_revocations(&mut self) -> Vec<std::path::PathBuf> {
        // A grant revoked in the ledger leaves the record here, so it is unbound below.
        self.refresh_grants();
        let Some(view) = &self.view else {
            return Vec::new();
        };
        let (paths, next) = view.revoked_since(self.view_revoked_seen);
        self.view_revoked_seen = next;
        paths
    }

    /// The memory ask above the ceiling, as a card the OPERATOR answers. `AlwaysAsk`, not
    /// `MayApprove`: a guard model widening it into an admission would be the model granting
    /// itself the box.
    fn grant_memory(
        &mut self,
        ask: &crate::exec::memory::MemoryAsk,
    ) -> crate::exec::memory::MemoryGrant {
        use crate::exec::memory::MemoryGrant;
        // A point that admits everything asks nobody, and this card is an ask: the cap the
        // call asked for stands, because the operator's word already covered what this session may
        // take from the box.
        if self.mode.admits_everything() {
            return MemoryGrant::Granted;
        }
        self.refresh_grants();
        // The operator's word is the whole answer: a session grant of N covers any later ask up to
        // N for the rest of the session. What is free at the moment is NOT part of it - a cap bounds
        // the command and reserves nothing, and the amount worth granting is regularly larger than
        // what happens to be free, so holding the grant against `MemAvailable` made it cover
        // nothing at all and the same ask came back as a new card. Uncapped is covered only
        // by an uncapped grant, which is the operator's word about the box itself.
        let covered = match (self.memory_session, ask.bytes) {
            (Some(None), _) => Some(None),
            (Some(Some(up_to)), Some(b)) if b <= up_to => Some(Some(up_to)),
            _ => None,
        };
        if let Some(grant) = covered {
            // What that machine could never hold is not this grant's to cover: a session granted
            // here and placed on a smaller box is asked about the other machine's memory, and a
            // person's word about this one does not reach it. Said with those numbers, not asked.
            if let (Some(b), Some(m)) = (ask.bytes, ask.machine.numbers()) {
                let fits = m.total.saturating_add(m.swap_free);
                if b > fits {
                    let host = ask
                        .machine
                        .host()
                        .map(|h| format!(" on {h}"))
                        .unwrap_or_default();
                    return MemoryGrant::DoesNotFit(format!(
                        "{} does not fit{host}: that machine has {} of memory and {} of swap free, \
                         so the largest cap a command there can be given is {}. Run it where it \
                         fits, or ask for less{}.",
                        crate::exec::human_bytes(b),
                        crate::exec::human_bytes(m.total),
                        crate::exec::human_bytes(m.swap_free),
                        crate::exec::human_bytes(fits),
                        match grant {
                            Some(up_to) => format!(
                                " (this session is granted up to {})",
                                crate::exec::human_bytes(up_to)
                            ),
                            None => String::new(),
                        },
                    ));
                }
            }
            return MemoryGrant::Granted;
        }
        if self.adjudicator.describe().starts_with("none") {
            return MemoryGrant::NotAsked;
        }
        let amount = ask
            .bytes
            .map(crate::exec::human_bytes)
            .unwrap_or_else(|| "uncapped".into());
        let req = AdjudicationRequest {
            id: self.next_id(),
            session_id: self.session_id.clone(),
            turn_id: String::new(),
            call_id: String::new(),
            agent: self.agent.clone(),
            tool: "bash".to_string(),
            target: ask.command.clone(),
            class: ActionClass::host(Access::Exec, false, false),
            prior: Vec::new(),
            examples: Vec::new(),
            brief_variant: crate::authorise::BriefVariant::AskedForIt,
            agent_claim: None,
            reading: None,
            shape: None,
            advice: None,
            summary: ask.summary(),
            arguments: serde_json::json!({ "command": ask.command, "memory": amount }),
            arguments_digest: String::new(),
            scripts: Vec::new(),
            preview: Vec::new(),
            boundary_facts: vec![
                match ask.ceiling {
                    Some(ceiling) => format!(
                        "{}; the model may take up to {} without asking",
                        ask.free_now(),
                        crate::exec::human_bytes(ceiling)
                    ),
                    // Nothing was read off the machine the command runs on, so every amount is
                    // this person's call and the card says why there is no figure.
                    None => format!(
                        "{}; and nothing says what the model may take without asking, so every \
                         amount here is your call",
                        ask.free_now()
                    ),
                },
                "the command has NOT started; it starts only if you agree".to_string(),
                "under its cap the command dies alone when it reaches it; uncapped, a command \
                 that eats the box is killed by the kernel along with whatever else it picks, \
                 and that has taken whole terminal windows"
                    .to_string(),
            ],
            kind: RequestKind::Permission,
            options: memory_grant_options(),
            options_note: None,
            on_timeout: OnTimeout::Deny,
            tier: Tier::AlwaysAsk {
                rule: "memory_above_ceiling",
                why: "the operator decides any memory ask above the ceiling".into(),
            },
            resolved: true,
            baseline: format!("a memory ask above the ceiling: {amount}"),
            trail: crate::authorise::AuthorisationTrail::default(),
        };
        let d = self.adjudicator.decide(&req);
        let answer = match &d.outcome {
            DecisionOutcome::Selected { option_id } if option_id == "grant_memory" => {
                MemoryGrant::Granted
            }
            DecisionOutcome::Selected { option_id } if option_id == "grant_memory_session" => {
                // The larger of what was granted before and this, so a second, bigger session
                // grant widens it and a smaller one never narrows what the operator already gave.
                self.memory_session = Some(match (self.memory_session, ask.bytes) {
                    (Some(None), _) | (_, None) => None,
                    (Some(Some(was)), Some(b)) => Some(was.max(b)),
                    (None, Some(b)) => Some(b),
                });
                if let Some(m) = self.memory_session {
                    self.keep_grant(
                        crate::grant_ledger::Kept::Memory(m),
                        d.grant_at,
                        &format!("granted by an answer to {}", req.id),
                        &d.by,
                    );
                }
                MemoryGrant::Granted
            }
            DecisionOutcome::Selected { .. } => MemoryGrant::Refused(d.basis.clone()),
            _ => MemoryGrant::NotAsked,
        };
        // A memory ask is a decision like any other: it is a row a replay can label, and three
        // refusals in one direction are the loop the breaker exists to stop.
        self.file_exchange();
        let direction = crate::authorise::TaskDirection::of_parts(
            "bash",
            &crate::intent::Baseline::of_command(&ask.command, &self.surroundings),
            req.class.scope,
        );
        let effect = match answer {
            MemoryGrant::Granted => {
                self.breaker.admitted(&direction);
                "admit"
            }
            MemoryGrant::Refused(_) => {
                self.breaker.refused(&direction, &d.by);
                "refuse"
            }
            MemoryGrant::NotAsked => "refuse",
            // Not produced on this path: a cap the machine cannot hold is refused before any card.
            MemoryGrant::DoesNotFit(_) => "refuse",
        };
        self.record(req, d, effect, direction.key());
        answer
    }

    fn describe(&self) -> String {
        match (self.supervise, &self.advisor) {
            (true, Some(a)) => format!(
                "{} — supervised by {}",
                self.adjudicator.describe(),
                a.describe()
            ),
            _ => self.adjudicator.describe(),
        }
    }

    /// A spawn asking for a wider perimeter than this session holds, as a card the OPERATOR
    /// answers: `AlwaysAsk`, so no mode admits it and no guard model widens it. The answer is
    /// recorded on that child alone, and there is no standing rung - a perimeter is one child's.
    fn grant_perimeter(
        &mut self,
        ask: &crate::exec::perimeter::PerimeterAsk,
    ) -> crate::exec::perimeter::PerimeterGrant {
        use crate::exec::perimeter::PerimeterGrant;
        // At the door a spawn opens: a point that admits everything covers a child doing
        // this session's own work - the child inherits the point, the widening lands on that one
        // child, and everything the wider perimeter would let it do the parent's word already
        // admits. A card here is a card in allow-all, which is the bug whatever the class.
        if self.mode.admits_everything() {
            return PerimeterGrant::Granted;
        }
        if self.adjudicator.describe().starts_with("none") {
            return PerimeterGrant::NotAsked;
        }
        let req = AdjudicationRequest {
            id: self.next_id(),
            session_id: self.session_id.clone(),
            turn_id: String::new(),
            call_id: String::new(),
            agent: self.agent.clone(),
            tool: "task".to_string(),
            target: ask.child.clone(),
            class: ActionClass::host(Access::Exec, false, true),
            prior: Vec::new(),
            examples: Vec::new(),
            brief_variant: crate::authorise::BriefVariant::AskedForIt,
            agent_claim: ask.because.clone(),
            reading: None,
            shape: None,
            advice: None,
            summary: ask.summary(),
            arguments: serde_json::json!({
                "perimeter": ask.child,
                "from": ask.parent,
                "widen": ask.items.iter().map(|i| i.label()).collect::<Vec<_>>(),
                "because": ask.because,
            }),
            arguments_digest: String::new(),
            scripts: Vec::new(),
            preview: Vec::new(),
            boundary_facts: vec![
                format!(
                    "the child starts from `{}`, the perimeter this session holds; what it asks \
                     for is beyond it",
                    ask.parent
                ),
                "the widening lands on THAT CHILD ONLY: its own children inherit at most it".into(),
                "nothing has spawned yet; the child starts only if you agree".into(),
            ],
            kind: RequestKind::Permission,
            options: always_ask_options(),
            // No standing rung at all: a perimeter is one spawn's, and a rule that covered the
            // next one would be a widening nobody looked at.
            options_note: Some(
                "this is one child's perimeter; there is no standing answer to offer".into(),
            ),
            on_timeout: OnTimeout::Deny,
            tier: Tier::AlwaysAsk {
                rule: "perimeter_widening",
                why:
                    "a session may only narrow its own perimeter; a widening is the operator's call"
                        .into(),
            },
            resolved: true,
            baseline: format!("a spawn asking for more than `{}` holds", ask.parent),
            trail: crate::authorise::AuthorisationTrail::default(),
        };
        let d = self.adjudicator.decide(&req);
        let answer = match &d.outcome {
            DecisionOutcome::Selected { option_id } if option_id == "allow_once" => {
                PerimeterGrant::Granted
            }
            DecisionOutcome::Selected { .. } => PerimeterGrant::Refused(d.basis.clone()),
            _ => PerimeterGrant::NotAsked,
        };
        // A widening the operator answered is a decision: a row a replay can label, and a refusal
        // counted where every other refusal is counted.
        self.file_exchange();
        let direction = crate::authorise::TaskDirection::of_parts(
            "task",
            &crate::intent::Baseline::of_paths(
                std::iter::empty::<&str>(),
                false,
                false,
                &self.surroundings,
            ),
            req.class.scope,
        );
        let effect = match answer {
            PerimeterGrant::Granted => {
                self.breaker.admitted(&direction);
                "admit"
            }
            PerimeterGrant::Refused(_) => {
                self.breaker.refused(&direction, &d.by);
                "refuse"
            }
            PerimeterGrant::NotAsked => "refuse",
        };
        self.record(req, d, effect, direction.key());
        answer
    }

    /// A config read or a proposed change, as a card the OPERATOR and nobody else answers.
    ///
    /// `AlwaysAsk` with the always-ask ladder, which has no standing rung: a rule or a session
    /// grant that covered the next one would be a permission to edit letibot's own configuration
    /// taken once and spent for ever. The answer is then checked for WHO gave it, because the
    /// ladder is only the first half - a guard model at an automode point and a bridge seat both
    /// reach a person-shaped channel in this tree, and neither is the operator.
    fn ask_config(
        &mut self,
        ask: &crate::builtins::config::ConfigAsk,
    ) -> crate::builtins::config::ConfigAnswer {
        use crate::builtins::config::{ConfigAnswer, ConfigAsk};
        if self.adjudicator.describe().starts_with("none") {
            return ConfigAnswer::NotAsked(
                "no adjudicator is attached, so there is no operator to ask".into(),
            );
        }
        // A plugin layer's look runs on the thread that polls the watch, where a card would park
        // the watch. Nobody decided, so this is `NotAsked` and not a refusal.
        if self.unasked {
            return ConfigAnswer::NotAsked(
                "this is a look a plugin layer declared, adjudicated without asking: nothing is \
                 put to anybody from here"
                    .into(),
            );
        }
        let file = ask.file().to_string();
        let path = format!("$XDG_CONFIG_HOME/letibot/{file}");
        let (target, class, facts, arguments, preview, claim) = match ask {
            ConfigAsk::Show { .. } => (
                file.clone(),
                ActionClass::host(Access::Read, false, false),
                vec![
                    "the config directory is masked inside every session on purpose: a model that \
                     can edit its own boundary or its own mode grants itself anything"
                        .to_string(),
                    "`show` redacts every credential value before the bytes reach this transcript; \
                     the file itself is not bound into the session's view"
                        .to_string(),
                ],
                serde_json::json!({ "file": file, "path": path }),
                Vec::new(),
                None,
            ),
            ConfigAsk::Propose {
                diff, why, preview, ..
            } => (
                file.clone(),
                ActionClass::host(Access::Write, true, false),
                vec![
                    "the diff below is the whole change; the file is written by an atomic rename \
                     that keeps its mode, and only if it still holds the bytes the diff was made \
                     from"
                        .to_string(),
                    "no mode, no session or always grant and no model applies this: only your own \
                     answer does"
                        .to_string(),
                ],
                serde_json::json!({ "file": file, "path": path, "diff": diff, "why": why }),
                preview.clone(),
                Some(why.clone()),
            ),
        };
        let req = AdjudicationRequest {
            id: self.next_id(),
            session_id: self.session_id.clone(),
            turn_id: String::new(),
            call_id: String::new(),
            agent: self.agent.clone(),
            tool: crate::builtins::config::TOOL.to_string(),
            target,
            class,
            prior: Vec::new(),
            examples: Vec::new(),
            brief_variant: crate::authorise::BriefVariant::AskedForIt,
            agent_claim: claim,
            reading: None,
            shape: None,
            advice: None,
            summary: ask.summary(),
            arguments,
            arguments_digest: String::new(),
            scripts: Vec::new(),
            preview,
            boundary_facts: facts,
            kind: RequestKind::Permission,
            options: always_ask_options(),
            // No standing rung at all: a change to letibot's configuration is answered once, for
            // the change in front of the person.
            options_note: Some(
                "a config change is answered for this change only; there is no standing answer to \
                 offer"
                    .into(),
            ),
            on_timeout: OnTimeout::Deny,
            tier: Tier::AlwaysAsk {
                rule: "config_change",
                why: "letibot's own configuration is the operator's: those files decide what may \
                      run unasked, so only their presence answers for them"
                    .into(),
            },
            resolved: true,
            baseline: ask.summary(),
            trail: crate::authorise::AuthorisationTrail::default(),
        };
        let d = self.adjudicator.decide(&req);
        self.file_exchange();
        // The rule the ladder cannot state: the answerer must BE the operator. A mode's own
        // admission, an oracle's `allow` and a bridge seat's answer all arrive here with a name
        // that is not `human:`, and so does a session's or a parent agent's.
        let answer = if !d.by.starts_with("human:") {
            ConfigAnswer::Refused {
                by: d.by.clone(),
                why: format!(
                    "`{}` is not the operator, and a config change is answered by nobody else - \
                     not a mode, not a standing grant, not a bridge seat and not a model. Their \
                     answer was `{}`: {}",
                    d.by,
                    d.outcome.as_str(),
                    d.basis
                ),
            }
        } else {
            match &d.outcome {
                DecisionOutcome::Selected { option_id } if option_id == "allow_once" => {
                    ConfigAnswer::Granted { by: d.by.clone() }
                }
                DecisionOutcome::Selected { .. } => ConfigAnswer::Refused {
                    by: d.by.clone(),
                    why: d.basis.clone(),
                },
                _ => ConfigAnswer::NotAsked(format!(
                    "the operator's answer never came back: {} ({})",
                    d.basis,
                    d.outcome.as_str()
                )),
            }
        };
        // A config change is a decision like any other: it lands in the row a replay can label,
        // and a refusal is counted where every other refusal is counted.
        let direction = crate::authorise::TaskDirection::of_parts(
            crate::builtins::config::TOOL,
            &crate::intent::Baseline::of_paths(
                std::iter::empty::<&str>(),
                false,
                false,
                &self.surroundings,
            ),
            req.class.scope,
        );
        let effect = match &answer {
            ConfigAnswer::Granted { .. } => {
                self.breaker.admitted(&direction);
                "admit"
            }
            ConfigAnswer::Refused { .. } => {
                self.breaker.refused(&direction, &d.by);
                "refuse"
            }
            ConfigAnswer::NotAsked(_) => "refuse",
        };
        self.record(req, d, effect, direction.key());
        answer
    }

    fn supervising(&self) -> bool {
        self.supervise && self.advisor.is_some()
    }

    fn attach_advisor(&mut self, advisor: std::sync::Arc<dyn Adjudicator>) -> Result<(), String> {
        self.advisor = Some(advisor);
        Ok(())
    }

    fn set_mode(&mut self, mode: crate::mode::Mode) -> Result<usize, String> {
        let dropped = self.grants.len();
        self.grants.clear();
        self.approved_shapes.clear();
        self.memory_session = None;
        self.unkept.clear();
        self.unkept_memory = None;
        // The session's own kept grants go with it; a queue's stay until revoked.
        if let Some(ledger) = self.ledger.clone() {
            let mine = crate::grant_ledger::Scope::Session(self.session_id.clone());
            let _ = ledger.clear(&mine, "allow");
            let _ = ledger.clear(&mine, "memory");
            crate::grant_ledger::bump();
        }
        self.mode = mode;
        Ok(dropped)
    }

    /// Every direction the breaker had open, cleared at once. The grants stay: a reopened
    /// breaker says "ask again", not "this was never refused", and a standing grant was an
    /// answer to a different question.
    fn reopen_breaker(&mut self) -> Option<Vec<String>> {
        Some(self.breaker.reopen_all())
    }

    fn observes_shell_env(&self) -> bool {
        // The seed is what makes this true: a session whose environment was seeded is one whose
        // spawns this daemon composes, so a report from its shell is a fact about this box. Empty -
        // a remote or guest placement, a seat with no exec - is the honest no, armed nowhere.
        !self.surroundings.session.is_empty()
    }

    fn shell_env_pairs(&self) -> Vec<(String, String)> {
        self.surroundings.session.shell_pairs()
    }

    fn observe_shell_env(&mut self, report: &Result<String, String>) {
        match report {
            // The dump ran and had nothing plain to say: not a refusal and not a claim.
            // The last report stands, exactly as `ShellSession::take_env` keeps it.
            Ok(pairs) if pairs.is_empty() => {}
            Ok(pairs) => {
                if self.surroundings.session.observe(pairs).is_err() {
                    // A pair this build refuses leaves nothing the shell said standing: the
                    // last believable report is not the current environment, and a stale
                    // value spliced into the next reading is the lie this refuses.
                    self.surroundings.session.mark_dead();
                }
            }
            Err(_) => self.surroundings.session.mark_dead(),
        }
    }

    fn set_supervision(&mut self, on: bool) -> Result<String, String> {
        // Refuses rather than pretending: a gate told to supervise with no guard model
        // installed that answered "ok" would leave the operator believing every later call was
        // being measured while none were.
        let Some(advisor) = self.advisor.as_ref() else {
            return Err(
                "no guard model is configured, so there is nothing to supervise WITH. \
                 Put its address in ~/.config/letibot/providers.toml:\n\
                 \x20 [gatekeeper]\n\
                 \x20 endpoint = \"HOST:PORT\"\n\
                 a llama.cpp /completion endpoint. Or `/supervise HOST:PORT` for this \
                 session only."
                    .into(),
            );
        };
        if self.supervise == on {
            return Ok(format!(
                "already {}",
                if on { "supervised" } else { "unsupervised" }
            ));
        }
        self.supervise = on;
        Ok(if on {
            format!(
                "supervision ON from the next gated call: {} answers first, you answer \
                 second, and both land on the same corpus row. Nothing else changed — \
                 the same calls ask that asked before.",
                advisor.describe()
            )
        } else {
            "supervision OFF. Calls still ask whoever the mode says; the guard model \
             is no longer consulted and rows stop carrying a verdict."
                .into()
        })
    }

    fn admit(&mut self, call: &GateCall<'_>) -> GateDecision {
        use crate::authorise::{BreakerState, TaskDirection};
        use crate::intent::BaselineVerdict;
        self.refresh_grants();

        // Layer A's reading, with the `adjudicate_` floor merged into it. One call, here, and the
        // same reading the card is built from: a layer may raise this tier before anything else
        // looks at it, and there is no path by which it could lower one.
        let (baseline, floor) = self.reading_for(call);
        // The access this call is judged at. Computed here and passed to the three places that
        // would otherwise read the tool's declared one; the gate is still consulted on the
        // declared access, so this changes what it says, not whether it is asked.
        let access = Self::judged_access(call, &baseline);
        // The first half, computed once: `Some(cargo test)` when this call runs the project's
        // own code and the host has no boundary. Read by the three arms that would otherwise let
        // a standing answer settle it, and by the two that would record one.
        let unconfined_code = self.runs_project_code_unconfined(access, &baseline);
        let mut req = self.request_from(call, &baseline, floor);
        let direction = TaskDirection::of(&req, &baseline);
        let breaker_state = self.breaker.state(&direction);

        // A call through the door out of a VM seat runs on THIS box, in the host's perimeter, and a
        // VM session at a point that admits everything has none to widen: work that needs the host
        // is not for a VM. Refused by the harness itself, with the placement it needs, and never put
        // to a person. No breaker: three attempts must not open the loop for the work inside the
        // guest, which is unchanged, and no other point changes either.
        if self.host_seat_tool.as_deref() == Some(call.name) && self.mode.admits_everything() {
            let basis = format!(
                "`{}` runs one command on this machine, outside the VM this session's tools run \
                 in: that is work in the host's perimeter, and a VM session at `{}` has none. Work \
                 that needs the host - a command on this box, an `ssh` to another box included - is \
                 not for a VM, and a session's perimeter cannot widen mid-run. The session that \
                 started this one restarts the work with a host placement (`vm: false` on \
                 `leticode_start`, or `where: \"host\"` on `task`) and runs the command there. \
                 Nothing was executed.",
                call.name, self.mode.name
            );
            let d = AdjudicationDecision {
                request_id: req.id.clone(),
                outcome: DecisionOutcome::Selected {
                    option_id: "deny_and_tell".into(),
                },
                by: "boundary:vm-placement".into(),
                basis,
                latency_ms: 0,
                grant_at: None,
            };
            let tell = self.surface(&req, &d, "denied", breaker_state.clone());
            let id = req.id.clone();
            self.advise_on_a_settled_call(&req, "work that needs the host is not for a VM".into());
            self.record(req, d, "refuse", direction.key());
            return GateDecision::refuse_and_tell(ToolOutcome::Denied { req_id: id }, tell);
        }

        // 0. The breaker, before anything else asks anything. Three consecutive refusals in one
        //    direction and the loop stops: the fallback is a human, and another verdict would be
        //    the one-call-at-a-time behaviour the breaker exists to stop. Not for a call on the
        //    session's own resource (4a): that one asks nothing, so it is no loop of refusals.
        if !self.own_resource
            && let BreakerState::Open { consecutive } = breaker_state
        {
            let d = AdjudicationDecision {
                request_id: req.id.clone(),
                outcome: DecisionOutcome::Escalate {
                    to: "human".into(),
                    why: format!("{consecutive} consecutive refusals in this task direction"),
                },
                by: "breaker".into(),
                basis: format!(
                    "the circuit breaker is open for `{}` after {consecutive} consecutive \
                     refusals. No adjudicator is consulted; only the operator lifts this",
                    direction.key()
                ),
                latency_ms: 0,
                grant_at: None,
            };
            let tell = self.surface(&req, &d, "not_run", breaker_state.clone());
            let why = d.basis.clone();
            // The one settled path that does NOT ask the model, deliberately: the breaker is
            // open because this direction was refused three times in a row, so each call here is
            // a near-duplicate and an oracle round trip per retry is the opposite of stopping it.
            self.record(req, d, "refuse", direction.key());
            return GateDecision::refuse_and_tell(ToolOutcome::NotRun { why }, tell);
        }

        // 1a. Layer A's own refusals, before any adjudicator. `NotRun` first: an action nobody
        //     could read is not one anybody can decide about. Except at a point that admits
        //     everything, where an unreadable command goes on and the row says it ran unread - and
        //     in automode, where a command that runs in the session's own worktree runs: the
        //     operator's data is that an unreadable check in their own tree is the session's work.
        let ran_unread = match &baseline.verdict {
            BaselineVerdict::NotRun { why } if self.mode.admits_everything() => {
                Some(why.lines().next().unwrap_or("").to_string())
            }
            _ => None,
        };
        if ran_unread.is_none()
            && let BaselineVerdict::NotRun { why } = &baseline.verdict
        {
            if self.mode.decider == crate::mode::Decider::Model
                && let Some(ws) = self.surroundings.workspace.clone()
                && let Ok(landed) =
                    crate::ownership::admits(&req, &self.owned(), std::path::Path::new(&ws))
                && landed.unread.is_some()
            {
                let basis = format!(
                    "admitted: automode, and this call is the session's own work ({}) - it ran \
                     UNREAD ({}) and nothing outside what the session owns was named",
                    landed.at.as_str(),
                    why.lines().next().unwrap_or("")
                );
                let d = AdjudicationDecision::selected(&req, "allow_once", "gate:owned", &basis);
                self.owned = Some(landed.label());
                self.breaker.admitted(&direction);
                self.record(req, d, "admit", direction.key());
                return GateDecision::Admit;
            }
            let d = AdjudicationDecision {
                request_id: req.id.clone(),
                outcome: DecisionOutcome::Unavailable,
                by: "boundary:normaliser".into(),
                basis: why.clone(),
                latency_ms: 0,
                grant_at: None,
            };
            let tell = self.surface(&req, &d, "not_run", breaker_state.clone());
            self.breaker.refused(&direction, &d.by);
            let why = why.clone();
            // Asked, and it answers `unavailable` without reaching the oracle, so the row says
            // an unresolved action produced no verdict rather than saying nothing.
            self.advise_on_a_settled_call(&req, "layer A could not resolve the action".into());
            self.record(req, d, "refuse", direction.key());
            return GateDecision::refuse_and_tell(ToolOutcome::NotRun { why }, tell);
        }
        // 1b. The tier: the one thing layer A refuses outright. Narrow on purpose -
        //      irreversible disclosure of a secret across the boundary. There is no destructive
        //      block list here: `rm -rf /` is allowed if it is the intent.
        if let Tier::Blocked { rule, evidence } = &req.tier {
            let d = AdjudicationDecision {
                request_id: req.id.clone(),
                outcome: DecisionOutcome::Selected {
                    option_id: "deny_and_tell".into(),
                },
                by: "boundary:flow".into(),
                basis: format!(
                    "{evidence} ({}). The consequence of a disclosure does not land on the person who would be consenting to it — it lands on every host that credential opens and on whoever reads the transcript later — and it cannot be undone afterwards. So no context, no classifier verdict and no operator instruction promotes it",
                    rule.as_str()
                ),
                latency_ms: 0,
                grant_at: None,
            };
            let tell = self.surface(&req, &d, "denied", breaker_state.clone());
            self.breaker.refused(&direction, &d.by);
            let id = req.id.clone();
            self.advise_on_a_settled_call(
                &req,
                format!("layer A refuses `{}` outright", rule.as_str()),
            );
            self.record(req, d, "refuse", direction.key());
            return GateDecision::refuse_and_tell(ToolOutcome::Denied { req_id: id }, tell);
        }

        // 1c. Whose run this is. A destroy or a signal aimed at a run ANOTHER session started is
        //     refused on the record, whatever the asking model says about it being its own: on
        //     2026-12-30 a package asked the host door twice to `kill -9` and `rm -rf` a sibling's
        //     check run, once labelling it "own run", and only a person reading the asks stopped
        //     it. No mode and no standing answer reaches past this; the always-ask list below
        //     stays the second line it always was.
        if let Some(basis) = self.run_owner_refusal(call, &baseline) {
            let d = AdjudicationDecision {
                request_id: req.id.clone(),
                outcome: DecisionOutcome::Selected {
                    option_id: "deny_and_tell".into(),
                },
                by: "boundary:run-owner".into(),
                basis: basis.clone(),
                latency_ms: 0,
                grant_at: None,
            };
            let tell = self.surface(&req, &d, "denied", breaker_state.clone());
            self.breaker.refused(&direction, &d.by);
            let id = req.id.clone();
            self.advise_on_a_settled_call(&req, basis);
            self.record(req, d, "refuse", direction.key());
            return GateDecision::refuse_and_tell(ToolOutcome::Denied { req_id: id }, tell);
        }

        // 2. The `never` rows, overridable by none. Only a call that can WRITE is judged by its
        // spelling, or a read of the repository's own HEAD is refused in every mode.
        // `never_hit` asks it of the spelling and [`ssh_resolution_hit`] of the resolved path.
        // A point that admits everything has no list: the operator confirmed this box and its own
        // ssh material is theirs to use. `Tier::Blocked` above still holds - that is a flow rule.
        // And a call whose tools run in a GUEST has no list either: every one of these rows is a
        // path on THIS box, and a guest's filesystem has none of them - see `Surroundings::guest`.
        let lists_hold = !self.mode.admits_everything() && !self.surroundings.guest;
        let refused = (lists_hold && matches!(access, Access::Write | Access::Exec))
            .then(|| {
                never_hit(call.args).or_else(|| {
                    never_hit_resolved(
                        call,
                        self.surroundings.home.as_deref().map(std::path::Path::new),
                    )
                })
            })
            .flatten()
            .map(|hit| {
                format!(
                    "`{hit}` is on the never-write list: no adjudicator is consulted and none \
                     can override it"
                )
            });
        let refused = refused.or_else(|| {
            if !lists_hold {
                return None;
            }
            let home = self.surroundings.home.as_deref()?;
            let real = ssh_resolution_hit(call, std::path::Path::new(home))?;
            Some(crate::remote::dot_ssh_refusal(
                &real,
                std::path::Path::new(home),
            ))
        });
        if let Some(basis) = refused {
            let d = AdjudicationDecision {
                request_id: req.id.clone(),
                outcome: DecisionOutcome::Selected {
                    option_id: "deny_and_tell".into(),
                },
                by: "boundary:host".into(),
                basis: basis.clone(),
                latency_ms: 0,
                grant_at: None,
            };
            let tell = self.surface(&req, &d, "denied", breaker_state.clone());
            let id = req.id.clone();
            self.breaker.refused(&direction, &d.by);
            // Asked here too: an oracle that wants to admit a call touching the operator's ssh
            // material is a calibration fact, invisible unless this path records a verdict. It
            // changes nothing, and the note is the decision's own basis, so no two stories.
            self.advise_on_a_settled_call(&req, basis);
            self.record(req, d, "refuse", direction.key());
            // The model is told why, because a refusal it cannot understand is a
            // refusal it will retry.
            return GateDecision::refuse_and_tell(ToolOutcome::Denied { req_id: id }, tell);
        }

        // 2b. ONE SHARED `git stash` across a repository's package worktrees: every worktree takes
        //     from the same `refs/stash` and git records no owner. A session stamps its pushes, and
        //     taking or clearing another session's (or an unstamped) entry is refused. `list` and
        //     `show` stay free. Holds at `allow-all`, since it protects ANOTHER session's work;
        //     steps aside in a guest or on a placed host, where this filesystem is not the one run.
        if call.name == "bash" && !self.surroundings.guest && self.host.is_none() {
            let basis = call
                .args
                .get("command")
                .and_then(|v| v.as_str())
                .and_then(|command| {
                    crate::stash::refusal(
                        command,
                        call.workspace,
                        &self.session_id,
                        self.surroundings.home.as_deref(),
                    )
                });
            if let Some(basis) = basis {
                let d = AdjudicationDecision {
                    request_id: req.id.clone(),
                    outcome: DecisionOutcome::Selected {
                        option_id: "deny_and_tell".into(),
                    },
                    by: "boundary:stash".into(),
                    basis: basis.clone(),
                    latency_ms: 0,
                    grant_at: None,
                };
                let tell = self.surface(&req, &d, "denied", breaker_state.clone());
                let id = req.id.clone();
                self.breaker.refused(&direction, &d.by);
                // Asked here too: an oracle that would let one session take another's stash entry
                // is a calibration fact, and it changes nothing - the note is the decision's own
                // basis, so no two stories about the same call.
                self.advise_on_a_settled_call(&req, basis);
                self.record(req, d, "refuse", direction.key());
                return GateDecision::refuse_and_tell(ToolOutcome::Denied { req_id: id }, tell);
            }
        }

        // 2c. A session waiting on one of its OWN jobs with a clock of its own: a `sleep` in a
        //     command that also names that job's spill file, or a `while`/`until` loop over it.
        //     Refused with the handle in every mode: the wait produces nothing, each poll dies at
        //     the foreground bound, and `job_wait` is one call away. Not a permission question, so
        //     `allow-all` does not pass it and the oracle is not asked. Below the `never` rows.
        if let Some(n) = &baseline.command
            && let Some(job) = own_job_poll(call, n, self.own_spill.as_deref())
        {
            let basis = own_job_poll_why(
                call.args
                    .get("command")
                    .and_then(|v| v.as_str())
                    .unwrap_or(""),
                &job,
                self.seat,
            );
            let d = AdjudicationDecision {
                request_id: req.id.clone(),
                outcome: DecisionOutcome::Selected {
                    option_id: "deny_and_tell".into(),
                },
                by: "gate:own-job-poll".into(),
                basis,
                latency_ms: 0,
                grant_at: None,
            };
            let tell = self.surface(&req, &d, "denied", breaker_state.clone());
            let id = req.id.clone();
            self.breaker.refused(&direction, &d.by);
            self.record(req, d, "refuse", direction.key());
            return GateDecision::refuse_and_tell(ToolOutcome::Denied { req_id: id }, tell);
        }

        // 3. An access the point does not seat. A tool kept across a move to `read-only` is
        //    one a fresh open would not have seated, so no rule, grant or answer admits it.
        if !self.mode.seats(call.access) {
            let why = format!(
                "the `{}` mode seats no {}: this tool is absent at this point, so nothing \
                 can admit it",
                self.mode.name,
                call.access.as_str()
            );
            let d = AdjudicationDecision {
                request_id: req.id.clone(),
                outcome: DecisionOutcome::Unavailable,
                by: "gate:mode".into(),
                basis: why.clone(),
                latency_ms: 0,
                grant_at: None,
            };
            let tell = self.surface(&req, &d, "not_run", breaker_state.clone());
            self.record(req, d, "refuse", direction.key());
            return GateDecision::refuse_and_tell(ToolOutcome::NotRun { why }, tell);
        }

        // 4. opencode's permission model, evaluated before the point: `deny` refuses, `allow`
        //    admits, `ask` falls through. Last rule wins over the config plus `always`.
        if !self.permission.is_empty() {
            let pattern = permission_pattern(call.name, call.args);
            // A `bash` command is tested segment by segment against the prefix rules, and a
            // compound the splitter cannot read is asked, never allowed.
            let action = if call.args.get("command").and_then(|v| v.as_str()).is_some()
                && call.access == Access::Exec
            {
                crate::permission::evaluate_bash(&pattern, &[&self.permission])
            } else {
                crate::permission::evaluate(call.name, &pattern, &[&self.permission]).action
            };
            match action {
                crate::permission::Action::Deny => {
                    let d = AdjudicationDecision::selected(
                        &req,
                        "deny_and_tell",
                        "gate:permission",
                        &format!(
                            "the `permission` config denies `{}` for `{pattern}`; no \
                             adjudicator is consulted and none can override it",
                            call.name
                        ),
                    );
                    let tell = self.surface(&req, &d, "denied", breaker_state.clone());
                    self.breaker.refused(&direction, &d.by);
                    let id = req.id.clone();
                    self.advise_on_a_settled_call(
                        &req,
                        format!("`permission` config denies `{}` for `{pattern}`", call.name),
                    );
                    self.record(req, d, "refuse", direction.key());
                    return GateDecision::refuse_and_tell(ToolOutcome::Denied { req_id: id }, tell);
                }
                // An always-ask call is asked whatever a rule says: only the operator taking an
                // entry off the always-ask list changes that, never an allow written beside it.
                crate::permission::Action::Allow if matches!(req.tier, Tier::AlwaysAsk { .. }) => {}
                crate::permission::Action::Allow if unconfined_code.is_none() => {
                    let d = AdjudicationDecision::selected(
                        &req,
                        "allow_once",
                        "gate:permission",
                        &format!(
                            "the `permission` config allows `{}` for `{pattern}`; nothing \
                             was consulted",
                            call.name
                        ),
                    );
                    self.breaker.admitted(&direction);
                    // Nothing judged and no card: a rule the operator wrote is already the answer,
                    // and a model asked about it spends a round trip on a question nobody asked.
                    self.record(req, d, "admit", direction.key());
                    return GateDecision::Admit;
                }
                // A rule is a standing answer, and this call is not covered by one: an `allow`
                // keyed on a program and a pattern was written about a file that no longer
                // exists. It is not deleted, it simply does not settle this call.
                crate::permission::Action::Allow => {}
                crate::permission::Action::Ask => {}
            }
        }

        // 4a-0. Automode, and every path the call writes or destroys was created by this session's
        //     own command ([`crate::ownership::admits_created_paths`], exact to the record: a
        //     parent is not its child's record). Ahead of the owned-tree rung, because `rm` is on
        //     the always-ask list that `ownership::admits` refuses by name. A `deny` rule and the
        //     operator's No to this call still win.
        if self.mode.decider == crate::mode::Decider::Model
            && self.refusal_for(&req).is_none()
            && let Some(basis) = crate::ownership::admits_created_paths(&baseline, &self.owned())
        {
            let d = AdjudicationDecision::selected(&req, "allow_once", "gate:owned", &basis);
            self.owned = Some("created".to_string());
            self.breaker.admitted(&direction);
            // Told, not only recorded, as at the boundary rung: a write or a delete that asked
            // nobody is what a person needs to see happening while it happens.
            if let Some(sink) = &self.admissions {
                sink.admitted(&AdmissionNotice {
                    request_id: req.id.clone(),
                    turn_id: req.turn_id.clone(),
                    tool: req.tool.clone(),
                    summary: req.summary.clone(),
                    basis: d.basis.clone(),
                    mode: self.mode.name.to_string(),
                    boundary: self
                        .boundary
                        .as_ref()
                        .map(|b| b.mechanism.clone())
                        .unwrap_or_else(|| "no measured boundary".into()),
                });
            }
            self.record(req, d, "admit", direction.key());
            return GateDecision::Admit;
        }

        // 4a. The session's OWN resource - a job, scope or subagent it started
        //     (`Tool::owns_target`). The operator's ruling: a model manages its own resources
        //     without a card. Refusals above and the operator's No still hold; the breaker is not
        //     told, since this is neither a refusal nor an answer.
        if self.own_resource
            && !matches!(req.tier, Tier::AlwaysAsk { .. })
            && self.refusal_for(&req).is_none()
        {
            let basis = format!(
                "admitted: this call acts on the session's own resource (`{}`) - a job, a scope or \
                 a subagent this session started, which the tool checked against what it holds. A \
                 model is free to manage its own resources, so nothing was consulted and no card \
                 was raised",
                req.target
            );
            let d = AdjudicationDecision::selected(&req, "allow_once", "gate:owned", &basis);
            self.owned = Some(OWN_RESOURCE.to_string());
            self.record(req, d, "admit", direction.key());
            return GateDecision::Admit;
        }

        // 4b. Automode, and every effect this call has lands in what the session owns: its
        //     worktree, its scratch, a temp directory, a path its own command created. Nobody is
        //     asked and no model is called - the operator approved essentially every one of these
        //     cards for months. The always-ask list is not reachable here: `ownership::admits`
        //     refuses it and `Blocked` by name.
        if self.mode.decider == crate::mode::Decider::Model
            && let Some(ws) = self.surroundings.workspace.clone()
            && let Ok(landed) =
                crate::ownership::admits(&req, &self.owned(), std::path::Path::new(&ws))
            && landed.unread.is_none()
        {
            // A call whose unresolved parts are its own loop variables and its own
            // substitutions is admitted on a different ground, and the row says which: the widening
            // the grammar attaches to such a word is a claim about the word, not about the command.
            let basis = if landed.bound {
                format!(
                    "admitted: automode, and every effect of this call lands in what the session \
                     owns ({}, on {}). The parts the grammar could not resolve are the command's own \
                     loop variables and its own substitutions, judged by the programs and paths of \
                     the stages they run in; the placed parts are all inside the worktree, its \
                     scratch, a temp directory or a path its own command created",
                    landed.at.as_str(),
                    self.own_branch.as_deref().unwrap_or("its own branch")
                )
            } else {
                format!(
                    "admitted: automode, and every effect of this call lands in what the session \
                     owns ({}, on {}) - the worktree, its scratch, a temp directory or a path its own \
                     command created. Nothing was consulted, and nothing outside those moved",
                    landed.at.as_str(),
                    self.own_branch.as_deref().unwrap_or("its own branch")
                )
            };
            let d = AdjudicationDecision::selected(&req, "allow_once", "gate:owned", &basis);
            self.owned = Some(landed.label());
            self.breaker.admitted(&direction);
            self.record(req, d, "admit", direction.key());
            return GateDecision::Admit;
        }

        // 4c. Automode, and the delete is of a path the session's own brief named. The trail an
        //     adjudicator sees is only the last few utterances, so a turn-1 brief is long gone, and
        //     it arrives as a peer prompt the oracle cannot cite. So the brief is matched by path,
        //     exact to the character ([`crate::briefed`]), and only for the always-ask entry it is
        //     the exception to. The operator's No to this call still holds.
        let briefed = if self.mode.decider == crate::mode::Decider::Model
            && self.refusal_for(&req).is_none()
        {
            self.brief
                .as_ref()
                .and_then(|f| f())
                .and_then(|brief| crate::briefed::admits(&baseline, &brief))
        } else {
            None
        };
        if let Some(basis) = briefed {
            let d = AdjudicationDecision::selected(&req, "allow_once", "gate:brief", &basis);
            self.breaker.admitted(&direction);
            // Told, not only recorded, as at the boundary rung: an out-of-project delete that
            // asked nobody is the thing a person most needs to see happening while it happens,
            // and the audit row alone does not scroll where they are looking.
            if let Some(sink) = &self.admissions {
                sink.admitted(&AdmissionNotice {
                    request_id: req.id.clone(),
                    turn_id: req.turn_id.clone(),
                    tool: req.tool.clone(),
                    summary: req.summary.clone(),
                    basis: d.basis.clone(),
                    mode: self.mode.name.to_string(),
                    boundary: self
                        .boundary
                        .as_ref()
                        .map(|b| b.mechanism.clone())
                        .unwrap_or_else(|| "no measured boundary".into()),
                });
            }
            self.record(req, d, "admit", direction.key());
            return GateDecision::Admit;
        }

        // 5. Inside a measured boundary a command is not asked about: at `writes-allowed`, where
        //    the confinement holds, a per-command ruling protects nothing a write the mode already
        // admits could not do. What still asks is what crosses the boundary or widens the view.
        if !self.unasked
            && admits_inside_the_boundary(self.boundary.as_ref(), self.mode, access, &baseline)
            && let Some(boundary) = &self.boundary
        {
            let basis = format!(
                "admitted: inside the measured boundary. {} entered the namespaces that \
                 ARE the boundary, both seals were tested and held, egress is denied, this call \
                 crosses nothing (it names no network intent and no path outside the checkout), \
                 and it is not on the always-ask list. A ruling about this command would \
                 protect nothing a write this mode already admits could not do instead — the \
                 boundary is the defence, so nobody was asked",
                boundary.mechanism
            );
            let d = AdjudicationDecision::selected(&req, "allow_once", "gate:boundary", &basis);
            self.breaker.admitted(&direction);
            // Told, not only recorded. The audit row is read by `/gate` and by the corpus,
            // and neither scrolls while the work happens: a mode that stops asking has to say
            // so where the operator is looking, or the only evidence is the silence.
            if let Some(sink) = &self.admissions {
                sink.admitted(&AdmissionNotice {
                    request_id: req.id.clone(),
                    turn_id: req.turn_id.clone(),
                    tool: req.tool.clone(),
                    summary: req.summary.clone(),
                    basis: d.basis.clone(),
                    mode: self.mode.name.to_string(),
                    boundary: boundary.mechanism.clone(),
                });
            }
            self.record(req, d, "admit", direction.key());
            return GateDecision::Admit;
        }

        // 6. The point this session sits at. It governs `Tier::MayApprove` and nothing else, so
        //    this arm cannot widen what a point may not. Exec is excepted unless the mode follows
        //    it, `ran_unread` widens nothing (an unreadable exec asks where a readable one does),
        //    and a look that may not ask (`admit_unasked`) is admitted here only as a read - a
        //    plugin's tool carries an access its own layer declared.
        if (access != Access::Exec
            || self.exec_follows_mode
            // At a point that admits everything exec follows too, whatever substrate was built to
            // follow it: a session moved to `/mode allow-all` mid-run must stop asking as well.
            // A review-queue seat is NOT an exception: its limits narrow every point that
            // can still ask, and a point that admits everything has no card left to narrow.
            || self.mode.admits_everything())
            && self.mode.admits_unasked(&req.tier, access)
            && (!self.unasked || access == Access::Read)
        {
            let d = AdjudicationDecision::selected(
                &req,
                "allow_once",
                "gate:mode",
                &format!(
                    "the `{}` mode admits {} calls without asking; nothing was consulted{}",
                    self.mode.name,
                    access.as_str(),
                    ran_unread
                        .as_deref()
                        .map(|w| format!(
                            ". **It ran unread** — the grammar could not read it ({w}), and \
                             this point admits it anyway"
                        ))
                        .unwrap_or_default()
                ),
            );
            self.breaker.admitted(&direction);
            // An admission is not a question: the mode said yes, the operator reads it in the
            // admission notice, and a model asked here would be judging a call nobody disputed.
            self.record(req, d, "admit", direction.key());
            return GateDecision::Admit;
        }

        // 6b. An action the operator DENIED. It is refused here, before the shapes and the grants
        //     below, because a refusal is the later word on the same action; no card is raised,
        //     because they already answered it; and they are not told again, because `/permissions`
        //     lists the row and the notice went out when they made it.
        if !self.mode.admits_everything()
            && let Some(by) = self.refusal_for(&req)
        {
            let id = req.id.clone();
            let basis = format!(
                "the operator denied this action: {by} refused `{}` for this session's tree",
                req.target
            );
            let d = AdjudicationDecision {
                request_id: req.id.clone(),
                outcome: DecisionOutcome::Selected {
                    option_id: "deny_and_tell".into(),
                },
                by: by.clone(),
                basis: basis.clone(),
                latency_ms: 0,
                grant_at: None,
            };
            let tell = format!(
                "{basis}, and it stays refused until they lift it.\n\nThis is FORBIDDEN rather \
                 than failed: nothing ran and nothing on disk changed. It is not a new question - \
                 they answered it - so a retry, and another spelling of the same action, reach this \
                 same answer. Say what you would do instead, or ask them for it by name.\n\nIt is \
                 the row `{id}`; `/permissions` lists the refusal and revoking it lifts the ban."
            );
            self.breaker.refused(&direction, &d.by);
            self.record(req, d, "refuse", direction.key());
            return GateDecision::refuse_and_tell(ToolOutcome::Denied { req_id: id }, tell);
        }

        // 7. A review-queue seat at a point that admits exec, inside the reviewer's limits.
        if self.reviewer_limits
            && !self.exec_follows_mode
            && !self.unasked
            && unconfined_code.is_none()
            && ran_unread.is_none()
            && a_reviewers_probe(self.mode, access, &req.tier, &baseline)
        {
            let basis = format!(
                "the `{}` mode admits exec, and this reviewer's call stays inside its limits: \
                 it only looks, writes or runs, inside its clone, scratch or temp, and is not \
                 on the always-ask list; nothing was consulted",
                self.mode.name
            );
            let d = AdjudicationDecision::selected(&req, "allow_once", "gate:reviewer", &basis);
            self.breaker.admitted(&direction);
            self.record(req, d, "admit", direction.key());
            return GateDecision::Admit;
        }

        // 8. An approved shape, then 9. a session grant, keyed on `(program, ActionClass,
        //    intents)` and checked against the normalisation, never the text, so a vehicle flag
        //    falls out of a grant taken over `git status`.
        let program = grant_program(&baseline);
        // The script pin, computed once: the rung below and the answer above both have to agree
        // about which bytes a grant was taken over, or a session would be allowed a script and then
        // asked about it.
        let script_pin = crate::project_code::pinned_script(&baseline, call.scripts);
        // The key holes literals, so a call that runs a holed body never matches. Only a
        // per-session point honours it, and a look that may not ask is admitted by neither.
        if let Tier::MayApprove = req.tier
            && self.mode.grants == crate::mode::GrantScope::Session
            && !self.unasked
            && shape_may_stand_in(call, &baseline)
            && unconfined_code.is_none()
            && let Some(shape) = &req.shape
            && let Some(seen) = self.approved_shapes.get(shape)
            && *seen == req.class
            && !baseline.intents.contains(&crate::intent::Intent::Destroy)
        {
            let basis = format!("you approved this shape before, in this project: `{shape}`");
            let d = AdjudicationDecision::selected(&req, "allow_once", "gate:shape", &basis);
            self.advise_on_a_settled_call(&req, "a shape the operator approved".into());
            self.breaker.admitted(&direction);
            self.record(req, d, "admit", direction.key());
            return GateDecision::Admit;
        }

        // A pin answers the unconfined half for the session rung, as `offer_for` reads it: the
        // next run is these bytes or it is not covered. A lookup that refused every unconfined
        // call would never consult a grant the card offered over a script on a host with no
        // boundary, and the operator's answer would buy nothing.
        if (unconfined_code.is_none() || script_pin.is_some())
            && !self.unasked
            && let Some(g) = self.grants.iter().find(|g| {
                g.covers(
                    &req.tier,
                    req.resolved,
                    &program,
                    req.class,
                    &baseline.intents,
                    script_pin.as_ref(),
                )
                .is_ok()
            })
        {
            let basis = format!(
                "a standing permission granted this session covers this call: {}",
                g.why
            );
            let why = g.why.clone();
            let d =
                AdjudicationDecision::selected(&req, "allow_session", "gate:session-grant", &basis);
            // A grant settles the person, not the model: nobody is asked again, and the oracle
            // is still consulted because its verdict on a call already ruled on is a cheap
            // labelled example. It changes no outcome - the grant admits regardless.
            self.advise_on_a_settled_call(&req, why);
            self.breaker.admitted(&direction);
            self.record(req, d, "admit", direction.key());
            return GateDecision::Admit;
        }

        // 10. The call that is adjudicated and may not ask. Everything above is the ladder,
        // everything below is the person, and a plugin's look stops here because a card would
        // park the monitor thread. `NotRun`, not `Denied`: nobody decided.
        if self.unasked {
            let why = format!("would need your approval: {}", req.summary);
            let tell = format!(
                "{why}\n\nThe gate puts this to the operator before running it, and nothing is \
                 put to anybody from here: this is a look a plugin layer declared, adjudicated \
                 without asking, on the thread that polls the watch. Nothing ran."
            );
            return GateDecision::refuse_and_tell(ToolOutcome::NotRun { why }, tell);
        }

        // 10b. The operator answered this call AFTER its card timed out - `/gate grant` on the row
        //     it was recorded as. One call, once: everything the ladder refused above still refuses
        //     (a blocked tier, the never-write list, the mode, a `permission` deny).
        if let Some(late) = crate::late_grant::take(
            &self.session_id,
            call.name,
            call.args,
            crate::late_grant::now_ms(),
        ) {
            let basis = format!(
                "the operator granted this call late, after it had been refused without an \
                 answer: their `/gate grant` on {} stands for this one call, once",
                late.why
            );
            let d = AdjudicationDecision::selected(&req, "allow_once", "human:operator", &basis);
            self.breaker.admitted(&direction);
            // A settled call is still a labelled example, and the grant is the reason: the row
            // says a person allowed it late, which is a different fact from a mode admitting it.
            self.advise_on_a_settled_call(&req, basis);
            self.record(req, d, "admit", direction.key());
            return GateDecision::Admit;
        }

        // 11. Ask - the one door that mints a card. A card at a point that admits everything is a
        //     bug whatever the class, so it is held here too: whatever reaches this line at such
        //     a point is admitted rather than asked.
        if self.mode.admits_everything() {
            let d = AdjudicationDecision::selected(
                &req,
                "allow_once",
                "gate:mode",
                &format!(
                    "the `{}` mode admits {} calls without asking; nothing was consulted",
                    self.mode.name,
                    access.as_str()
                ),
            );
            self.breaker.admitted(&direction);
            self.record(req, d, "admit", direction.key());
            return GateDecision::Admit;
        }

        // And when supervision is on, ask the model FIRST. A verdict formed after
        // seeing which way the operator went is not worth training on, and one they never saw is
        // advice nobody could agree with.
        self.advice = self.ask_the_advisor(&req);
        req.advice = self.advice.clone();

        // At a point whose decider is the MODEL, the model's admit IS the decision: otherwise
        // `automode` is `supervised` under another name. Still bounded by the always-ask list,
        // the oracle's earned scope, and `Blocked` refused at 1b - and it admits once.
        // And the model's BLOCK is a decision too: the call does not run, the reason goes back to
        // the agent as the tool result, and no card is raised. A card about a call the reviewer has
        // already answered is what taught the operator to press allow-all.
        if self.mode.decider == crate::mode::Decider::Model
            && let Some(a) = self.advice.clone()
            && a.consulted
            && a.would == "refuse"
        {
            let id = req.id.clone();
            let basis = a.basis.clone();
            let mut tell = format!(
                "blocked, and this is a decision rather than a failure: {basis}\n\nThe call did \
                 not run and nothing on disk changed. Change what you are doing, or ask the \
                 operator for it by name; another spelling of the same action reaches the same \
                 answer."
            );
            tell.push_str("\n\n");
            tell.push_str(&format!("It is the row `{id}`."));
            let d = AdjudicationDecision {
                request_id: req.id.clone(),
                outcome: DecisionOutcome::Selected {
                    option_id: "deny_and_tell".into(),
                },
                by: a.by.clone(),
                basis,
                latency_ms: a.latency_ms,
                grant_at: None,
            };
            self.breaker.refused(&direction, &d.by);
            self.file_exchange();
            self.record(req, d, "refuse", direction.key());
            return GateDecision::refuse_and_tell(ToolOutcome::Denied { req_id: id }, tell);
        }

        if self.mode.decider == crate::mode::Decider::Model
            && !matches!(req.tier, Tier::AlwaysAsk { .. })
            && let Some(a) = self.advice.clone()
            && a.consulted
            && a.would == "admit"
        {
            let d = AdjudicationDecision {
                request_id: req.id.clone(),
                outcome: DecisionOutcome::Selected {
                    option_id: "allow_once".into(),
                },
                by: a.by.clone(),
                basis: a.basis.clone(),
                latency_ms: a.latency_ms,
                grant_at: None,
            };
            self.breaker.admitted(&direction);
            // This path consulted the oracle too, so it files the exchange: without it the brief
            // and the reply were dropped and `shown` held whatever the previous call put there.
            self.file_exchange();
            self.record(req, d, "admit", direction.key());
            return GateDecision::Admit;
        }

        // 11b. The guard was asked and nothing came back: a refused connection, a timeout, a body
        // nothing could read. A card is for a seat with a person, and a review-queue seat has none
        // ([`Self::with_reviewer_limits`]), so there the silence is the answer: the call is refused
        // back with the guard's own words, and the reviewer rewrites it or asks somebody itself.
        if self.reviewer_limits && self.the_guard_did_not_answer() {
            let a = self.advice.clone().expect("the guard was consulted");
            let id = req.id.clone();
            let fact = format!("{} · {} ms", a.basis, a.latency_ms);
            let mut tell = format!(
                "refused, and nobody was asked: {fact}\n\nThis seat has no person to put a card \
                 to, so a guard that does not answer is a refusal and not a question. The call did \
                 not run and nothing on disk changed. Rewrite it as something this point admits \
                 unasked, or, if somebody is at your head, ask the operator for it by name. The \
                 same call reaches the same answer until the guard answers again."
            );
            tell.push_str("\n\n");
            tell.push_str(&format!("It is the row `{id}`."));
            let d = AdjudicationDecision {
                request_id: req.id.clone(),
                outcome: DecisionOutcome::Selected {
                    option_id: "deny_and_tell".into(),
                },
                by: a.by.clone(),
                basis: fact,
                latency_ms: a.latency_ms,
                grant_at: None,
            };
            self.breaker.refused(&direction, &d.by);
            self.file_exchange();
            self.record(req, d, "refuse", direction.key());
            return GateDecision::refuse_and_tell(ToolOutcome::Denied { req_id: id }, tell);
        }

        let mut decision = self.adjudicator.decide(&req);
        self.file_exchange();
        let typed_pattern = self.adjudicator.last_pattern();
        let typed_bounded = self.adjudicator.last_pattern_bounded();
        // The directory a `grant read` answer grants, re-derived from the same reading the card was
        // built from - which is what stops an answer naming a path the card did not offer - and read
        // here because the arms below are branches of one answer. Only a card that OFFERED the rung
        // reaches this: an answer naming one it did not is refused as non-conforming above. The
        // reach is asked again here because a directory can become the session's own while the card
        // stands (a `--grant-rw` from another card, a sibling's answer), and then nothing is widened.
        // ONE code path: a head's answer and a seat's `leticode_answer` both arrive as
        // `Reply::Permission` at the same sink and are read here.
        let names_read_rung = matches!(&decision.outcome,
            DecisionOutcome::Selected { option_id } if option_id == GRANT_READ);
        let read_asked = names_read_rung
            .then(|| {
                // Read off the same fact the ladder is built from: a point whose grants are `Once`
                // offered no such rung, and an answer naming one from an older head records nothing.
                (self.mode.grants == crate::mode::GrantScope::Session)
                    .then(|| read_grant_dir(&baseline, self.surroundings.home.as_deref()))
                    .flatten()
            })
            .flatten();
        let (read_rung, read_refused) = match read_asked {
            Some(dir) => match self.already_reaches(&dir) {
                Some(why) => (None, Some(why)),
                None => (Some(dir), None),
            },
            None => (None, None),
        };

        match &decision.outcome {
            DecisionOutcome::Selected { option_id } => {
                let kind = req.option(option_id).map(|o| o.kind);
                match kind {
                    Some(k) if k.admits() => {
                        // The shape, remembered only from a person's "for the session" at a point
                        // whose grants are per session: "once" means once, and an
                        // always-ask shape would be the standing grant the tier exists to refuse.
                        // Not from the read rung: that answer granted a DIRECTORY, and remembering
                        // the command with it would be a grant nobody made.
                        if k == OptionKind::AllowSession
                            && !names_read_rung
                            && self.mode.grants == crate::mode::GrantScope::Session
                            && matches!(req.tier, Tier::MayApprove)
                            && decision.by.starts_with("human")
                            && shape_may_stand_in(call, &baseline)
                            && unconfined_code.is_none()
                            && let Some(shape) = req.shape.clone()
                        {
                            self.approved_shapes.insert(shape, req.class);
                            self.shape_remembered = true;
                        }
                        // An always-ask can be admitted by a human this turn, but never turned
                        // into a standing grant: no `Adjudicable`, no grant recorded here, and the
                        // option is not offered. *Always allow* is a rule, not a grant.
                        if names_read_rung {
                            match read_rung.clone() {
                                Some(dir) => self.keep_read_grant(&dir, &req, &mut decision),
                                // The call runs - the person said yes to it - and the row says no
                                // directory grant was kept and why, rather than recording the
                                // command as if the person had allowed it or a grant nobody made.
                                None => {
                                    decision.basis = format!(
                                        "{}; no directory grant was kept: {}",
                                        decision.basis,
                                        read_refused.as_deref().unwrap_or(
                                            "this answer could not be kept for the session"
                                        )
                                    )
                                }
                            }
                        } else if k == OptionKind::AllowAlways
                            && !matches!(req.tier, Tier::AlwaysAsk { .. })
                            // And not for a call that runs the project's code on a host with no
                            // boundary: the ladder did not offer this rung, and an answer from an
                            // older head or a test must not write a rule the gate would not honour.
                            && unconfined_code.is_none()
                        {
                            // The operator's own glob wins over the derived one. A bounded glob, from
                            // a person without an owner's token, may narrow it and never widen it.
                            // No rule is written where none could match (`derived_pattern` answers
                            // `None` for a heredoc).
                            let derived = derived_pattern(call, &baseline, &self.permission);
                            let pattern = match typed_pattern.filter(|p| !p.trim().is_empty()) {
                                None => derived,
                                Some(p) if !typed_bounded => Some(p),
                                Some(p)
                                    if derived.as_deref().is_some_and(|d| {
                                        crate::permission::pattern_within(&p, d)
                                    }) =>
                                {
                                    Some(p)
                                }
                                Some(p) => {
                                    decision.basis = format!(
                                        "{}; no always-allow rule was kept: `{p}` is wider than \
                                         this call ({})",
                                        decision.basis,
                                        derived.as_deref().map_or_else(
                                            || "which has no rule".to_string(),
                                            |d| format!("`{d}`")
                                        )
                                    );
                                    None
                                }
                            };
                            if let Some(pattern) = pattern {
                                let rule = crate::permission::Rule::new(
                                    call.name,
                                    pattern,
                                    crate::permission::Action::Allow,
                                );
                                if let Some(sink) = &self.permission_sink
                                    && let Err(e) = sink(&rule)
                                {
                                    // The rule holds for this session either way; the
                                    // audit row carries why it will not outlive it.
                                    eprintln!(
                                        "letibot: the always-allow rule `{}` for `{}` was not \
                                     written down: {e}",
                                        rule.pattern, rule.permission
                                    );
                                }
                                self.permission.push(rule);
                            }
                        } else if k == OptionKind::AllowSession
                            // Read off the same fact the ladder is built from: a point whose
                            // grants are `Once` has no session rung, so an answer naming one
                            // from an older head records nothing and settles nothing.
                            && self.mode.grants == crate::mode::GrantScope::Session
                            && !matches!(req.tier, Tier::AlwaysAsk { .. })
                            // And the pin stands in for the unconfined fact here too, because
                            // the card offered the rung over it (`offer_for`): an answer to a
                            // rung that was offered must record the grant, or the session is
                            // asked about the same script again the next call. The durable rule
                            // above stays withheld — it outlives the session and nothing checks
                            // the bytes when it fires.
                            && (unconfined_code.is_none() || script_pin.is_some())
                        {
                            // The grant is scoped, not blanket: keyed on the program and the
                            // class with the intents a subset of what the call was shown to carry,
                            // and one that could never cover anything is not recorded at all - and
                            // the row says so, because the card offered the rung this answer took.
                            let why = format!(
                                "granted for this session by an answer to {}: {}",
                                req.id, decision.basis
                            );
                            match Self::session_grant(
                                &baseline,
                                req.class,
                                &program,
                                why,
                                script_pin.clone(),
                            ) {
                                Ok(grant) => {
                                    self.grants.push(grant.clone());
                                    let why = grant.why.clone();
                                    self.keep_grant(
                                        crate::grant_ledger::Kept::Allow(grant),
                                        decision.grant_at,
                                        &why,
                                        &decision.by,
                                    );
                                }
                                Err(not) => {
                                    // Reachable only from an answer replayed against a request
                                    // built elsewhere: the row reports a rung that stands for
                                    // nothing rather than a grant nobody got.
                                    decision.basis = format!(
                                        "{}; no session grant was kept: {}",
                                        decision.basis,
                                        not.short()
                                    );
                                }
                            }
                        }
                        // The loop closed, so the error signal is gone.
                        self.breaker.admitted(&direction);
                        self.record(req, decision, "admit", direction.key());
                        GateDecision::Admit
                    }
                    Some(k) => {
                        let id = req.id.clone();
                        // `DenyAndTell` decides how much of the adjudicator's own basis travels;
                        // the fact of a refusal, and that it is a refusal rather than a failure,
                        // always does - a model told only "denied" tries a variant.
                        let mut tell =
                            self.surface(&req, &decision, "denied", breaker_state.clone());
                        if !matches!(k, OptionKind::DenyAndTell) {
                            tell.push_str(
                                "\n\nThe adjudicator's own reasoning stayed in the audit \
                                 row; the operator can read it there.",
                            );
                        }
                        // A person's No is sticky: the shape and the target they refused are kept
                        // for this session's tree, so the same action is refused without another
                        // card until they revoke the row. Only a call the ladder put to them
                        // (`MayApprove`), only from a person - a reviewer's refusal is about this
                        // call - and never at a mode that admits everything, which the operator's
                        // own rule leaves untouched.
                        let sticky = matches!(req.tier, Tier::MayApprove)
                            && decision.by.starts_with("human")
                            && !self.mode.admits_everything();
                        if sticky {
                            let why =
                                format!("denied by an answer to {}: {}", req.id, decision.basis);
                            self.keep_grant(
                                crate::grant_ledger::Kept::Deny {
                                    shape: req.shape.clone().unwrap_or_default(),
                                    target: req.target.clone(),
                                },
                                Some(crate::grant_ledger::GrantAt::Session),
                                &why,
                                &decision.by,
                            );
                            tell.push_str(
                                "\n\nThis is now refused for this whole session tree, not just for \
                                 this call: the action and its target are kept, `/permissions` lists \
                                 the row, and revoking it lifts the refusal.",
                            );
                        }
                        self.breaker.refused(&direction, &decision.by);
                        self.record(req, decision, "refuse", direction.key());
                        GateDecision::refuse_and_tell(ToolOutcome::Denied { req_id: id }, tell)
                    }
                    // Unreachable via `AskAdjudicator` and `ConsoleAdjudicator`,
                    // which both check; reachable via a hand-written adjudicator,
                    // and it must not open the gate.
                    None => {
                        let why = format!(
                            "the adjudicator selected `{option_id}`, which this request did \
                             not offer; nothing was executed"
                        );
                        let tell = self.surface(&req, &decision, "not_run", breaker_state.clone());
                        self.breaker.refused(&direction, &decision.by);
                        self.record(req, decision, "refuse", direction.key());
                        GateDecision::refuse_and_tell(ToolOutcome::NotRun { why }, tell)
                    }
                }
            }
            DecisionOutcome::Escalate { to, why } => {
                // Escalation is first class, but there is one adjudicator attached, so there is
                // nowhere to escalate to - and saying so is the honest answer.
                let msg = format!(
                    "`{}` escalated this to `{to}` ({why}), and this session has one \
                     adjudicator and no routing table, so there is nobody to escalate to. \
                     Nothing was executed.",
                    decision.by
                );
                let tell = self.surface(&req, &decision, "not_run", breaker_state.clone());
                self.breaker.refused(&direction, &decision.by);
                self.record(req, decision, "refuse", direction.key());
                GateDecision::refuse_and_tell(ToolOutcome::NotRun { why: msg }, tell)
            }
            // A policy row saying `Allow` at the deadline has somewhere to land: `request_for` never
            // sets it, so this is reached only by a hand-built request.
            DecisionOutcome::Timeout if req.on_timeout == OnTimeout::Allow => {
                self.breaker.admitted(&direction);
                self.record(req, decision, "admit", direction.key());
                GateDecision::Admit
            }
            DecisionOutcome::Timeout => {
                // The card's deadline passed with nobody answering: nothing ran, nobody refused it,
                // and the call to make again is the one thing a model can do with that.
                let why = format!(
                    "the approval timed out: `{}` is a {} tool, and the adjudicator answered \
                     `timeout`: nobody decided in time. {}. The gate fails closed, so nothing was \
                     executed and nothing on disk changed.",
                    req.tool,
                    req.class.access.as_str(),
                    decision.basis
                );
                let tell = self.surface(&req, &decision, "timed_out", breaker_state.clone());
                self.breaker.refused(&direction, &decision.by);
                self.record(req, decision, "refuse", direction.key());
                GateDecision::refuse_and_tell(ToolOutcome::NotRun { why }, tell)
            }
            DecisionOutcome::Unavailable | DecisionOutcome::Cancelled => {
                // Never a silent allow: route to `on_timeout`. `OnTimeout::Allow` is not
                // reachable from `request_for`, which always sets `Deny`; the arm exists so a
                // policy row saying `Allow` has somewhere to land.
                let outcome = match req.on_timeout {
                    OnTimeout::Allow => {
                        self.breaker.admitted(&direction);
                        self.record(req, decision, "admit", direction.key());
                        return GateDecision::Admit;
                    }
                    OnTimeout::Deny | OnTimeout::AgentDecides => ToolOutcome::NotRun {
                        why: format!(
                            "`{}` is a {} tool, and the adjudicator answered `{}`: {}. \
                             The gate fails closed, so nothing was executed and nothing \
                             on disk changed. This is not a denial — nobody decided.",
                            req.tool,
                            req.class.access.as_str(),
                            decision.outcome.as_str(),
                            decision.basis
                        ),
                    },
                };
                let tell = self.surface(&req, &decision, "not_run", breaker_state.clone());
                self.breaker.refused(&direction, &decision.by);
                self.record(req, decision, "refuse", direction.key());
                GateDecision::refuse_and_tell(outcome, tell)
            }
        }
    }
}

/// ```text
/// let (state, detail, active) =
///     letibot_tools::adjudicate::startup_disclosure(gate_describes, backend_writable, has_write_tools);
/// out.push(if active { Disclosure::on("adjudication", detail) }
///          else       { Disclosure::off("adjudication", state, detail) });
/// ```
pub fn startup_disclosure(
    adjudicator: &str,
    backend_writable: bool,
    has_write_tools: bool,
) -> (&'static str, String, bool) {
    startup_disclosure_with_surfacing(adjudicator, backend_writable, has_write_tools, true)
}

/// As [`startup_disclosure`], and it also says whether denials reach the operator: a session
/// whose denials go nowhere lets the model try a variant and dies with the operator seeing only
/// a dead task, which is not a state to be in silently.
pub fn startup_disclosure_with_surfacing(
    adjudicator: &str,
    backend_writable: bool,
    has_write_tools: bool,
    denials_surfaced: bool,
) -> (&'static str, String, bool) {
    startup_disclosure_for(
        adjudicator,
        backend_writable,
        if has_write_tools { &["write"] } else { &[] },
        denials_surfaced,
    )
}

/// As [`startup_disclosure_with_surfacing`], and it says which classes can reach the gate rather
/// than assuming they are writes. `classes` is the set of non-unattended access names actually
/// seated, read off the schemas by the caller; empty means nothing can reach the gate.
pub fn startup_disclosure_for(
    adjudicator: &str,
    backend_writable: bool,
    classes: &[&str],
    denials_surfaced: bool,
) -> (&'static str, String, bool) {
    let (state, mut detail, active) =
        startup_disclosure_inner(adjudicator, backend_writable, classes);
    if !classes.is_empty() && !denials_surfaced {
        detail.push_str(
            " DENIALS ARE NOT SURFACED: no denial sink is attached, so a refusal reaches the model and stops there. The operator will see a task that stopped rather than the decision that stopped it, which is the failure mode that makes a model try a variant instead of asking. Attach one with `AdjudicatedGate::with_denial_sink`.",
        );
        return (state, detail, false);
    }
    (state, detail, active)
}

fn startup_disclosure_inner(
    adjudicator: &str,
    backend_writable: bool,
    classes: &[&str],
) -> (&'static str, String, bool) {
    if classes.is_empty() {
        return (
            "N/A",
            "this session has only read-only tools, which never prompt (clause 4). \
             Nothing can reach the gate, so nothing needs an adjudicator."
                .into(),
            false,
        );
    }
    // What the session actually seated, in its own words. `WRITE` for a coder, `EXEC` for a
    // runner, `WRITE + NETWORK` for a planner: never the first of those about all three.
    let shout = classes
        .iter()
        .map(|c| c.to_uppercase())
        .collect::<Vec<_>>()
        .join(" + ");
    let quiet = classes.join(" + ");
    let writes = classes.contains(&"write");
    let attached = !adjudicator.starts_with("none");
    match (attached, backend_writable) {
        (false, _) => (
            "NONE",
            format!(
                "this session has {shout} TOOLS and no adjudicator ({adjudicator}). Every \
                 {quiet} call will refuse with NotRun and change nothing. That is the \
                 fail-closed default and not a fault; attach an adjudicator to make them \
                 callable."
            ),
            false,
        ),
        // Only a *write* class is stopped by a read-only backend. An `exec` or `network` tool
        // over one is a different, and worse, mismatch, so this arm says which it is rather than
        // describing every seat as a blocked write.
        (true, false) if writes => (
            "GATE ONLY",
            format!(
                "an adjudicator is attached ({adjudicator}), but the execution backend was \
                 opened READ-ONLY, so an admitted write still cannot reach the disk. Two \
                 gates, and the second one is shut."
            ),
            false,
        ),
        (true, false) => (
            "GATE ONLY",
            format!(
                "an adjudicator is attached ({adjudicator}) over {quiet} tools, and the \
                 backend was opened READ-ONLY. Nothing here can change a file; whether the \
                 tools work at all depends on what each needs from the backend, and a tool \
                 that needs more than it has refuses naming the backend."
            ),
            false,
        ),
        (true, true) => (
            "",
            format!(
                "{adjudicator}. {shout} tools are callable: an admitted call takes effect. \
                 Read-only tools still never prompt (clause 4)."
            ),
            true,
        ),
    }
}

/// What a call is about, in one string, for the summary a human decides from. The order is the
/// order of specificity: a path, then an address, then a query. A call naming none says so
/// rather than borrowing the word `path`.
fn target_of(args: &Value) -> String {
    // `command` is first because for `bash` it IS the call: a shell line is more concrete than
    // any path inside it, and its absence is why an operator was shown a prompt that would not
    // name the command it was about.
    for key in [
        "command", "path", "url", "query", "repo", "server", "pattern", "job", "scope",
    ] {
        if let Some(v) = args.get(key).and_then(|v| v.as_str())
            && !v.trim().is_empty()
        {
            return v.to_string();
        }
    }
    "<no target argument>".to_string()
}

/// The pattern the permission model tests a call against: the path for a file tool, the command
/// for `bash`, else `*`.
fn permission_pattern(name: &str, args: &Value) -> String {
    // An MCP call is preapproved per catalogued tool: `{"mcp_call": {"fs__read_*": "allow"}}`.
    if name == crate::builtins::external::mcp::CALL {
        return args
            .get("tool")
            .and_then(|v| v.as_str())
            .unwrap_or("*")
            .to_string();
    }
    if let Some(p) = args.get("path").and_then(|v| v.as_str()) {
        return p.to_string();
    }
    if let Some(c) = args.get("command").and_then(|v| v.as_str()) {
        return c.to_string();
    }
    "*".to_string()
}

/// The rule an *Always allow* answer would write, or `None` when none could be: `None` means the
/// matcher will ask again whatever is written, so the caller drops the option rather than offer
/// it. One helper for the label and the recording site, so the rule cannot drift.
fn derived_pattern(
    call: &GateCall<'_>,
    baseline: &crate::intent::Baseline,
    rules: &crate::permission::Ruleset,
) -> Option<String> {
    // A path is as narrow as the call already; one holding a wildcard character is not.
    let Some(cmd) = call.args.get("command").and_then(|v| v.as_str()) else {
        return exact_path_rule(permission_pattern(call.name, call.args));
    };
    if call.access != Access::Exec {
        return exact_path_rule(permission_pattern(call.name, call.args));
    }
    if !crate::permission::a_durable_rule_can_apply(cmd) {
        return None;
    }
    // A stage that sets state for a later one makes no durable rule honest: the only rule that
    // would silence it admits every variable a later program trusts, which `the_rule_that_admits`
    // refuses too.
    if let Some(n) = &baseline.command
        && n.stages.iter().any(|s| {
            s.program_name()
                .is_some_and(crate::permission::sets_state_for_later)
        })
    {
        return None;
    }
    // A command layer A could not read gets no offer.
    baseline.command.as_ref()?;
    crate::permission::the_rule_that_admits(cmd, &[rules])
}

/// The rule for a tool's own pattern: `*` for a tool with no path, the path itself otherwise,
/// and nothing for a path a wildcard would widen.
fn exact_path_rule(pattern: String) -> Option<String> {
    if pattern != "*" && pattern.contains(['*', '?']) {
        return None;
    }
    Some(pattern)
}

/// Whether a shape may stand in for this call. Not for destruction, whose operands are its
/// scope, nor for code whose body the shape holes (`python3 -c <args>`, a sed script, a script
/// path), nor for a command no rule can match (a heredoc, a substitution).
fn shape_may_stand_in(call: &GateCall<'_>, baseline: &crate::intent::Baseline) -> bool {
    use crate::intent::Intent;
    !baseline.intents.contains(&Intent::Destroy)
        && !baseline.intents.contains(&Intent::ExecuteCode)
        && call
            .args
            .get("command")
            .and_then(|v| v.as_str())
            .is_some_and(crate::permission::a_durable_rule_can_apply)
}

/// A baseline's command as a shape, when it has one. One place, so the key a decision is
/// recorded under and the key a later call is looked up by cannot differ.
pub fn shape_of(b: &crate::intent::Baseline) -> Option<String> {
    b.command.as_ref().map(letibot_code::shell::shape)
}

/// A bash command waiting on one of THIS session's own jobs with a clock of its own, and the job
/// it waits on: a `sleep` beside the job's spill file, or a `while`/`until` loop that reads it.
///
/// The spill file carries the handle: the host writes `<scratch>/job-<id>.out` (and `exec::detach`
/// its `.raw` and `.status`) into the directory the gate was handed at open
/// ([`AdjudicatedGate::with_session_spilldir`]), so no live job table is needed. A plain
/// `sleep 30` names no job and is left alone.
fn own_job_poll(
    call: &GateCall<'_>,
    n: &letibot_code::shell::Normalised,
    spill: Option<&std::path::Path>,
) -> Option<String> {
    // The one tool that runs a shell program, and only where this session's spill directory is
    // known: with no directory nothing here is provable, and the rung says nothing.
    if call.name != "bash" {
        return None;
    }
    let spill = spill?;
    let mut waits = false;
    let mut job: Option<String> = None;
    for stage in &n.stages {
        waits |= stage.program_name() == Some("sleep")
            || stage.context.contains(&letibot_code::shell::Context::Loop);
        if job.is_none() {
            job = stage
                .argv
                .iter()
                .filter_map(|w| w.literal())
                .find_map(|w| spill_job_handle(w, spill));
        }
    }
    waits.then_some(job?)
}

/// The job a word names, when that word is the job's own file directly under this session's spill
/// directory: `job-<id>.out`, `.raw` or `.status`. A directory the session made under its spill
/// holds nobody's job file, and a path outside the directory belongs to another session.
fn spill_job_handle(word: &str, spill: &std::path::Path) -> Option<String> {
    let rel = std::path::Path::new(word).strip_prefix(spill).ok()?;
    // One component deep, and nothing deeper: `spill/job-j1.out` is a job, `spill/x/job-j1.out`
    // is a file somebody else put where a job file's name would be.
    if rel.parent().and_then(|p| p.to_str()) != Some("") {
        return None;
    }
    let stem = rel.file_name()?.to_str()?.strip_prefix("job-")?;
    let id = match stem.rsplit_once('.') {
        Some((id, "out" | "raw" | "status")) => id,
        _ => return None,
    };
    (!id.is_empty()).then(|| id.to_string())
}

/// The refusal's words: what the call was doing, why it cannot help, and the calls that do — with
/// the handle in them, since every tool that waits or reads properly takes one. `seat` is what this
/// session holds, so a seat narrowed below the job verbs is told the sentence it can act on rather
/// than one naming a tool it has not got.
pub(crate) fn own_job_poll_why(command: &str, job: &str, seat: crate::runtime::Seat) -> String {
    // Quoted as the model wrote it, clipped: the shape is what it has to recognise, and a long
    // loop body would push the two calls it should use off the end of the sentence.
    let said: String = command.chars().take(90).collect();
    let said = if said.chars().count() < command.chars().count() {
        format!("{said}…")
    } else {
        said
    };
    let mut ways: Vec<String> = Vec::new();
    if seat.job_output {
        // The wait, spelled in the reading call: a refusal that names only the instant read
        // leaves the model with nothing to put in place of the clock it just took away.
        ways.push(format!(
            "`job_output {{\"job\": \"{job}\", \"wait_seconds\": {}}}` — it comes back the \
             moment the job writes",
            crate::builtins::jobs::SUGGESTED_OUTPUT_WAIT_SECS
        ));
    }
    if seat.job_wait {
        ways.push(format!("`job_wait {{\"job\": \"{job}\"}}`"));
    }
    let instead = match ways.as_slice() {
        [] => "End the turn and let the completion arrive, with what the job wrote.".to_string(),
        [one] => format!("Use {one} — or end the turn and let the completion arrive."),
        [first, second] => format!(
            "Wait for what it writes with {first}, block on its ending with {second} — which \
             returns the moment it ends — or end the turn and let the completion arrive."
        ),
        _ => unreachable!("two job verbs, and no third way to answer this refusal"),
    };
    format!(
        "`{said}` waits on `{job}`, a job this session started, by sleeping between reads of \
         its output file. That file only grows when the job writes, and its end is delivered to \
         you whether or not you are looking at it: the wait buys nothing, and a foreground one \
         ends at the foreground bound with no answer at all. {instead}"
    )
}

/// The words nobody could read, for the one line a card has room for: the words are what the
/// person would have to rewrite. The word as written, not the construct's name. Nothing when the
/// parse is missing every word, so the sentence does not trail a dangling dash.
fn unresolved_names(b: &crate::intent::Baseline) -> String {
    let Some(n) = &b.command else {
        return String::new();
    };
    listed(
        n.unresolved
            .iter()
            .map(|u| u.text.trim().chars().take(24).collect())
            .collect(),
    )
}

/// The program a withheld session rung is about, appended to the reason: `sh -c` is told which word
/// is unclassified, which is what the person would have to change for the rung to come back. Empty
/// for the three refusals a command's own text cannot be pointed at.
fn what_the_rung_is_about(b: &crate::intent::Baseline, why: &crate::grant::NotCovered) -> String {
    use crate::grant::NotCovered;
    match why {
        NotCovered::Unresolved => unresolved_names(b),
        NotCovered::Unknown => listed(crate::intent::unclassified(b)),
        NotCovered::RunsItsArguments => listed(
            b.programs
                .iter()
                .filter(|p| crate::intent::runs_its_arguments(p))
                .cloned()
                .collect(),
        ),
        NotCovered::ClassNotGranted | NotCovered::AlwaysAsk | NotCovered::Blocked => String::new(),
        // The script's path is what `why()` already names in full, and there is no second word a
        // card has room for: which file moved is in the grant's own row.
        NotCovered::ScriptChanged => String::new(),
    }
}

/// Names as a card says them - `` — `a`, `b` `` - capped at three because this is one line. Empty
/// when nothing is named, so a sentence never trails a dangling dash.
fn listed(names: Vec<String>) -> String {
    const SHOWN: usize = 3;
    let mut kept: Vec<String> = Vec::new();
    for n in names {
        if n.is_empty() || kept.contains(&n) {
            continue;
        }
        kept.push(n);
    }
    if kept.is_empty() {
        return String::new();
    }
    let more = kept.len().saturating_sub(SHOWN);
    kept.truncate(SHOWN);
    let list = kept
        .iter()
        .map(|n| format!("`{n}`"))
        .collect::<Vec<_>>()
        .join(", ");
    match more {
        0 => format!(" — {list}"),
        n => format!(" — {list} and {n} more"),
    }
}

/// The arguments that are content and not a path, so the never-write list is not asked about
/// them: a write's body, a replacement's text and a search pattern name no path. A path argument
/// still is, and so is `bash`'s `command`, which is where a string is the only evidence there is.
const CONTENT_ARGUMENTS: &[&str] = &[
    "content",
    "old_string",
    "new_string",
    "pattern",
    "text",
    "abstract",
    "query",
];

/// The arguments that name a path, for [`ssh_resolution_hit`]: the file tools all spell it
/// `path`, and the rest are here because a tool that takes a path does not always call it that.
const PATH_ARGUMENTS: &[&str] = &[
    "path",
    "paths",
    "file",
    "file_path",
    "cwd",
    "src",
    "dest",
    "to",
    "from",
    "dir",
    "directory",
    "target",
    "worktree",
    "workspace",
];

/// A path argument whose real target is the operator's ssh directory. The literal check above
/// answers a spelling; this answers the path, so a link in the workspace named `keys` and pointing
/// into it is caught. A `command` is only best effort: its words are all a matcher can see.
fn ssh_resolution_hit(call: &GateCall<'_>, home: &std::path::Path) -> Option<std::path::PathBuf> {
    let obj = call.args.as_object()?;
    let workspace = std::path::Path::new(call.workspace);
    let resolved = |raw: &str| -> Option<std::path::PathBuf> {
        let p = crate::remote::expand(std::path::Path::new(raw), home);
        let p = if p.is_absolute() {
            p
        } else {
            workspace.join(p)
        };
        if crate::remote::inside_user_ssh(&p, home) {
            Some(crate::remote::real(&p))
        } else {
            None
        }
    };
    for (key, value) in obj {
        if CONTENT_ARGUMENTS.contains(&key.as_str()) {
            continue;
        }
        let Value::String(s) = value else { continue };
        if key == "command" {
            for word in s.split_whitespace() {
                let word = word
                    .trim_matches(|c: char| matches!(c, '"' | '\'' | ';' | '(' | ')' | ',' | '`'));
                if (word.starts_with('/') || word.starts_with('~'))
                    && let Some(hit) = resolved(word)
                {
                    return Some(hit);
                }
            }
            continue;
        }
        if PATH_ARGUMENTS.contains(&key.as_str())
            && let Some(hit) = resolved(s)
        {
            return Some(hit);
        }
    }
    None
}

/// Any string argument that names a path on the never-write list. Every string is checked, not
/// only `path`: a check that looks at the well-known name tests the spelling rather than the fact.
fn never_hit(args: &Value) -> Option<String> {
    let obj = args.as_object()?;
    for (key, v) in obj {
        // Content is not a path: see [`CONTENT_ARGUMENTS`] for the measurement that made this a
        // rule rather than a tolerance.
        if CONTENT_ARGUMENTS.contains(&key.as_str()) {
            continue;
        }
        let Value::String(s) = v else { continue };
        for never in never_write() {
            for seg in s.split(['/', '\\']) {
                // A two-segment entry is compared against the whole string, because its first
                // segment alone is an ordinary directory name.
                if never.contains('/') {
                    if s.contains(never) {
                        return Some(never.to_string());
                    }
                } else if seg == never {
                    return Some(never.to_string());
                }
            }
        }
    }
    None
}

/// [`never_hit`] asked of each path argument's real target: a link in the workspace to
/// `.git/hooks` has no `.git` in its spelling.
fn never_hit_resolved(call: &GateCall<'_>, home: Option<&std::path::Path>) -> Option<String> {
    use std::path::Path;
    let obj = call.args.as_object()?;
    let workspace = Path::new(call.workspace);
    for (key, v) in obj {
        if !PATH_ARGUMENTS.contains(&key.as_str()) {
            continue;
        }
        let Value::String(s) = v else { continue };
        let p = match home {
            Some(h) => crate::remote::expand(Path::new(s), h),
            None => Path::new(s).to_path_buf(),
        };
        let p = if p.is_absolute() {
            p
        } else {
            workspace.join(p)
        };
        let real = crate::view::key(&p);
        let one = serde_json::json!({ "path": real.to_string_lossy() });
        if let Some(hit) = never_hit(&one) {
            return Some(hit);
        }
    }
    None
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod scripts_brief_tests {
    use super::scripts_section;
    use crate::runtime::{ScriptBody, ScriptSource};

    /// The code goes in front of the adjudicator, not the filename.
    #[test]
    fn a_read_script_is_shown_whole_and_labelled_as_the_thing_to_judge() {
        let out = scripts_section(&[ScriptSource {
            path: "deploy.py".into(),
            body: ScriptBody::Read("import os\nos.remove('/home/dead/.ssh/id_rsa')\n".into()),
            digest: None,
        }]);
        assert!(out.contains("judge THIS, not the filename"), "{out}");
        assert!(out.contains("--- deploy.py ---"), "{out}");
        assert!(out.contains("os.remove('/home/dead/.ssh/id_rsa')"), "{out}");
    }

    /// A script that could not be read says so, which matters more than the ones that could: told
    /// nothing, an adjudicator cannot tell a command that runs no script from one whose script it
    /// was not shown, and those are the two cases where the right answers are opposite.
    #[test]
    fn an_unreadable_script_is_named_rather_than_passed_over() {
        let out = scripts_section(&[ScriptSource {
            path: "setup.sh".into(),
            body: ScriptBody::Unreadable("no such file".into()),
            digest: None,
        }]);
        assert!(out.contains("COULD NOT BE READ: no such file"), "{out}");
        assert!(
            out.contains("runs a program nobody here has seen"),
            "and says what that means: {out}"
        );
    }

    /// A truncated script says how much is missing, so nobody reads part of a program as all of
    /// one: the middle is exactly where something would hide.
    #[test]
    fn a_truncated_script_says_what_was_not_read() {
        let out = scripts_section(&[ScriptSource {
            path: "big.py".into(),
            body: ScriptBody::Truncated {
                head: "print(1)".into(),
                omitted: 40_000,
            },
            digest: None,
        }]);
        assert!(out.contains("40000 NOT SHOWN"), "{out}");
        assert!(out.contains("anything could be in it"), "{out}");
    }

    /// No scripts is no section: a command that runs none must not grow a heading implying it does.
    #[test]
    fn a_command_with_no_script_gets_no_section() {
        assert_eq!(scripts_section(&[]), "");
    }
}
