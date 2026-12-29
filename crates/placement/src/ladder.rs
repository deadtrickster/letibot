//! The ladder: ordered pure rules over one snapshot. The first rule that narrows to one choice is
//! the `why`; a close call at the bottom is left for qwen4 (P6) and decided by rule 9 until then.

use serde::{Deserialize, Serialize};

use crate::needs::{Builds, Needs};
use crate::snapshot::{Door, HostState, Probe, Snapshot};

/// A learned fail rate at or past this drops a door at the budget rule.
pub const FAIL_HIGH: f64 = 0.5;

/// Two doors whose learned rates differ by less than this share are a close call.
pub const TPS_MARGIN: f64 = 0.10;

/// Two hosts whose spare cores differ by less than this are a close call.
pub const SPARE_MARGIN: f64 = 1.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Rule {
    #[serde(rename = "operator_pinned")]
    OperatorPinned,
    Sticky,
    HostHard,
    BuildsRust,
    Staging,
    Vision,
    Window,
    Budget,
    SeatDefault,
    CheapestFit,
    Default,
}

impl Rule {
    /// The ladder in order, as the design numbers it 0..10.
    pub const ORDER: [Rule; 11] = [
        Rule::OperatorPinned,
        Rule::Sticky,
        Rule::HostHard,
        Rule::BuildsRust,
        Rule::Staging,
        Rule::Vision,
        Rule::Window,
        Rule::Budget,
        Rule::SeatDefault,
        Rule::CheapestFit,
        Rule::Default,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Rule::OperatorPinned => "operator_pinned",
            Rule::Sticky => "sticky",
            Rule::HostHard => "host-hard",
            Rule::BuildsRust => "builds-rust",
            Rule::Staging => "staging",
            Rule::Vision => "vision",
            Rule::Window => "window",
            Rule::Budget => "budget",
            Rule::SeatDefault => "seat-default",
            Rule::CheapestFit => "cheapest-fit",
            Rule::Default => "default",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Seat {
    #[default]
    Headless,
    Interactive,
}

/// `[seat] default` as the seat's file says it, for a seat with no head. The ladder does not read
/// the file: whoever does hands the word in on the request. These are the same two answers as
/// `leticode_config::SeatDefault`, spelled here to keep the crate pure. `Vm` is the default here
/// for the same reason it is the key's default there: a file that says nothing wants a guest.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SeatDefault {
    /// A firecode VM, where one can boot.
    #[default]
    Vm,
    /// The machine itself, warm taps or not.
    Host,
}

/// What a session already runs on, for a resume or a re-place.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sticky {
    pub door: String,
    /// `None` is this box.
    pub host: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Request {
    pub needs: Needs,
    pub requester: String,
    #[serde(default)]
    pub seat: Seat,
    #[serde(default)]
    pub sticky: Option<Sticky>,
    /// The operator named a model or a host: not a placement request.
    #[serde(default)]
    pub pinned: bool,
    /// The operator's own start: exempt from the contention cap.
    #[serde(default)]
    pub exempt: bool,
    /// A move of this running session: its own seat is not counted against it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub moving: Option<String>,
    /// `[seat] default` for this start's workspace. Rule 8 takes a warm VM slot only for a seat
    /// whose file wants a guest, so a box with a free tap cannot move a `host` seat into one.
    /// `Vm` is what a request built without reading the file says, which is what a file that
    /// says nothing says too.
    #[serde(default)]
    pub seat_default: SeatDefault,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DecidedBy {
    Ladder,
    Qwen4,
    Default,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Candidate {
    pub door: String,
    pub host: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Placed {
    pub door: String,
    pub model: String,
    pub pool: String,
    /// `None` is this box.
    pub host: Option<String>,
    /// `Some(true)` a VM, `Some(false)` the plain host, `None` left to `[seat] default`.
    pub vm: Option<bool>,
    pub rule: Rule,
    pub decided_by: DecidedBy,
    pub why: String,
    /// The close call's candidates, when rule 10 saw one; else the chosen pair alone.
    pub candidates: Vec<Candidate>,
    /// `CARGO_BUILD_JOBS` for a rust build start.
    pub cargo_jobs: Option<u32>,
    /// Rule 9's own pick, kept when qwen4 chose another candidate, so the outcome can score it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ladder_pick: Option<Candidate>,
    /// qwen4's raw line, or the word for why it was not asked or not heeded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub brain: Option<String>,
}

impl Placed {
    /// The bridge's `host:NAME` / `host` spelling.
    pub fn placement(&self) -> String {
        match (&self.host, self.vm) {
            (Some(h), Some(true)) => format!("vm:{h}"),
            (Some(h), _) => format!("host:{h}"),
            (None, Some(true)) => "vm".into(),
            (None, _) => "host".into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum Decision {
    /// Rule 0: logged, not placed.
    Pinned,
    Placed(Placed),
    /// Fits, but no seat or no spare now: queue it. `pools` are the full pools it waits on.
    Wait {
        rule: Rule,
        why: String,
        pools: Vec<String>,
    },
    /// Never fits on this fleet as declared: refused by name, not queued.
    Refused {
        rule: Rule,
        why: String,
    },
}

/// One place a session's tools may run: a declared host, or this box when no need named one.
#[derive(Clone, Copy)]
enum Spot<'a> {
    Here,
    Host(&'a HostState),
}

impl<'a> Spot<'a> {
    fn name(self) -> Option<&'a str> {
        match self {
            Spot::Here => None,
            Spot::Host(h) => Some(&h.name),
        }
    }
    fn spare(self) -> Option<f64> {
        match self {
            Spot::Here => None,
            Spot::Host(h) => h.spare,
        }
    }
    fn placed(self) -> usize {
        match self {
            Spot::Here => 0,
            Spot::Host(h) => h.placed,
        }
    }
}

/// Run the ladder for one request.
pub fn decide(snap: &Snapshot, req: &Request) -> Decision {
    if req.pinned {
        return Decision::Pinned;
    }
    let needs = &req.needs;
    let host_mode = needs.asks_for_a_host(&snap.local);
    let mut narrowed = Narrowed {
        host_mode,
        ..Narrowed::default()
    };

    // 2: host-hard
    let mut spots: Vec<Spot> = if host_mode {
        let mut dropped: Vec<String> = Vec::new();
        let kept: Vec<Spot> = snap
            .hosts
            .iter()
            .filter(|h| match host_drop(h, needs) {
                Some(why) => {
                    dropped.push(format!("{} ({why})", h.name));
                    false
                }
                None => true,
            })
            .map(Spot::Host)
            .collect();
        if kept.is_empty() {
            return Decision::Refused {
                rule: Rule::HostHard,
                why: format!(
                    "no host in {} fits {}: {}",
                    snap.files.hosts,
                    needs.words(),
                    if dropped.is_empty() {
                        "it declares none".to_string()
                    } else {
                        dropped.join(", ")
                    }
                ),
            };
        }
        kept
    } else {
        vec![Spot::Here]
    };
    let doors_all: Vec<&Door> = snap.doors.iter().collect();
    narrowed.note(Rule::HostHard, doors_all.len(), spots.len());

    // 3: builds-rust
    let mut cargo_jobs = None;
    if needs.builds == Builds::Rust {
        let jobs = needs.jobs() as f64;
        let rusty: Vec<Spot> = spots
            .iter()
            .copied()
            .filter(|s| matches!(s, Spot::Host(h) if h.rust))
            .collect();
        if rusty.is_empty() {
            return Decision::Refused {
                rule: Rule::BuildsRust,
                why: format!(
                    "no host left in {} is a build host: flag one `build`, or declare its \
                     `rustc_wrapper`, `cargo_home` or `stable_paths`",
                    snap.files.hosts
                ),
            };
        }
        let mut short: Vec<String> = Vec::new();
        let ready: Vec<Spot> = rusty
            .into_iter()
            .filter(|s| {
                let Spot::Host(h) = s else { return false };
                if h.gate_held {
                    short.push(format!("{} holds the gate slot", h.name));
                    return false;
                }
                match h.spare {
                    Some(sp) if sp >= jobs => true,
                    Some(sp) => {
                        short.push(format!("{} {sp:.1} spare cores", h.name));
                        false
                    }
                    None => {
                        short.push(format!("{} spare unknown", h.name));
                        false
                    }
                }
            })
            .collect();
        if ready.is_empty() {
            return Decision::Wait {
                rule: Rule::BuildsRust,
                why: format!(
                    "no build host has {} spare cores now: {}",
                    needs.jobs(),
                    short.join(", ")
                ),
                pools: Vec::new(),
            };
        }
        spots = ready;
        narrowed.note(Rule::BuildsRust, doors_all.len(), spots.len());
    }

    // 4: staging
    if needs.staging.is_some() {
        let class = needs.class().unwrap_or("deploy").to_string();
        spots.retain(|s| matches!(s, Spot::Host(h) if h.has_class(&class) && !h.gate_held));
        if spots.is_empty() {
            return Decision::Refused {
                rule: Rule::Staging,
                why: format!(
                    "no host left in {} carries the `{class}` flag (or `{class}-only`), so none \
                     takes a staging stack",
                    snap.files.hosts
                ),
            };
        }
        narrowed.note(Rule::Staging, doors_all.len(), spots.len());
    }

    // 5: vision
    let mut doors = doors_all;
    if needs.vision {
        doors.retain(|d| d.vision);
        if doors.is_empty() {
            return Decision::Refused {
                rule: Rule::Vision,
                why: format!(
                    "no door in {} takes images: mark one `vision = true`, or use a catalogued \
                     model whose modalities include images",
                    snap.files.providers
                ),
            };
        }
        narrowed.note(Rule::Vision, doors.len(), spots.len());
    }

    // 6: window
    if let Some(want) = needs.window {
        let biggest = doors.iter().filter_map(|d| d.window).max();
        doors.retain(|d| d.window.is_some_and(|w| w >= want));
        if doors.is_empty() {
            return Decision::Refused {
                rule: Rule::Window,
                why: format!(
                    "no door in {} has a {}k window; the largest declared is {}",
                    snap.files.providers,
                    want / 1024,
                    biggest.map_or("none".into(), |b| format!("{}k", b / 1024))
                ),
            };
        }
        narrowed.note(Rule::Window, doors.len(), spots.len());
    }

    // 7: budget
    let mut out: Vec<String> = Vec::new();
    let mut full_pools: Vec<String> = Vec::new();
    doors.retain(|d| match budget_drop(snap, d, req) {
        Some((why, full)) => {
            if full && !full_pools.contains(&d.pool) {
                full_pools.push(d.pool.clone());
            }
            out.push(format!("{} {why}", d.name));
            false
        }
        None => true,
    });
    if doors.is_empty() {
        return Decision::Wait {
            rule: Rule::Budget,
            why: format!(
                "no seat free that fits {}: {}",
                needs.words(),
                out.join(", ")
            ),
            pools: full_pools,
        };
    }
    narrowed.note(Rule::Budget, doors.len(), spots.len());

    // 1: sticky - the session's door and place, when every rule above still lets them.
    let sticky = req.sticky.as_ref();
    if let Some(s) = sticky
        && let Some(d) = doors.iter().find(|d| d.name.eq_ignore_ascii_case(&s.door))
        && let Some(spot) = spots
            .iter()
            .copied()
            .find(|sp| same_spot(*sp, s.host.as_deref(), snap))
    {
        return Decision::Placed(placed(
            snap,
            req,
            d,
            spot,
            Rule::Sticky,
            DecidedBy::Ladder,
            Vec::new(),
            cargo_jobs_for(needs, spot),
        ));
    }

    // 9: cheapest-fit
    let warm = |d: &Door| sticky.is_some_and(|s| s.door.eq_ignore_ascii_case(&d.name));
    doors.sort_by_key(|d| door_key(snap, d, warm(d)));
    spots.sort_by_key(|s| spot_key(*s));
    let (door, spot) = (doors[0], spots[0]);
    cargo_jobs = cargo_jobs.or(cargo_jobs_for(needs, spot));

    // 10: a close call left in a dimension no rule narrowed is the default's; qwen4 picks
    // among these once P6 lands.
    let close_doors: Vec<&Door> = if narrowed.door.is_none() {
        doors
            .iter()
            .copied()
            .filter(|d| close_door(snap, door, d, warm(door), warm(d)))
            .collect()
    } else {
        vec![door]
    };
    let close_spots: Vec<Spot> = if narrowed.spot.is_none() {
        spots
            .iter()
            .copied()
            .filter(|s| close_spot(spot, *s))
            .collect()
    } else {
        vec![spot]
    };
    if close_doors.len() > 1 || close_spots.len() > 1 {
        let mut cands = Vec::new();
        for d in &close_doors {
            for s in &close_spots {
                cands.push(Candidate {
                    door: d.name.clone(),
                    host: host_name(snap, *s),
                });
            }
        }
        return Decision::Placed(placed(
            snap,
            req,
            door,
            spot,
            Rule::Default,
            DecidedBy::Default,
            cands,
            cargo_jobs,
        ));
    }
    if let Some(rule) = narrowed.first() {
        return Decision::Placed(placed(
            snap,
            req,
            door,
            spot,
            rule,
            DecidedBy::Ladder,
            Vec::new(),
            cargo_jobs,
        ));
    }
    Decision::Placed(placed(
        snap,
        req,
        door,
        spot,
        Rule::CheapestFit,
        DecidedBy::Ladder,
        Vec::new(),
        cargo_jobs,
    ))
}

/// The doors and pools a request fits before the budget rule: the pools it would wait on.
pub fn fitting_pools(snap: &Snapshot, req: &Request) -> Vec<String> {
    let mut probe = snap.clone();
    probe.held.clear();
    probe.waiters.clear();
    for d in &mut probe.doors {
        d.taken = Some(0);
        d.quota_out = false;
        d.fail_rate = None;
    }
    let mut pools: Vec<String> = Vec::new();
    for d in &snap.doors {
        let mut one = probe.clone();
        one.doors.retain(|x| x.name == d.name);
        if matches!(
            decide(
                &one,
                &Request {
                    sticky: None,
                    ..req.clone()
                }
            ),
            Decision::Placed(_)
        ) && !pools.contains(&d.pool)
        {
            pools.push(d.pool.clone());
        }
    }
    pools
}

/// The first rule that left one door, and the first that left one place.
#[derive(Default)]
struct Narrowed {
    door: Option<Rule>,
    spot: Option<Rule>,
    /// With no host need there is no choice of place to narrow.
    host_mode: bool,
}

impl Narrowed {
    fn note(&mut self, rule: Rule, doors: usize, spots: usize) {
        if self.door.is_none() && doors == 1 {
            self.door = Some(rule);
        }
        if self.host_mode && self.spot.is_none() && spots == 1 {
            self.spot = Some(rule);
        }
    }

    /// The earlier of the two in ladder order.
    fn first(&self) -> Option<Rule> {
        let at = |r: Rule| Rule::ORDER.iter().position(|x| *x == r);
        match (self.door, self.spot) {
            (Some(a), Some(b)) => Some(if at(a) <= at(b) { a } else { b }),
            (a, b) => a.or(b),
        }
    }
}

/// Why rule 2 drops a host, or `None` to keep it.
fn host_drop(h: &HostState, needs: &Needs) -> Option<String> {
    let named = |list: &[String]| list.iter().any(|n| n.eq_ignore_ascii_case(&h.name));
    if !needs.host.only.is_empty() && !named(&needs.host.only) {
        return Some("not in `only`".into());
    }
    if named(&needs.host.avoid) {
        return Some("in `avoid`".into());
    }
    if h.out() {
        return Some("flagged `out`".into());
    }
    let class = needs.class();
    if let Some(only) = h.only_class()
        && !class.is_some_and(|c| c.eq_ignore_ascii_case(&only))
    {
        return Some(format!("takes `{only}` starts only"));
    }
    if let Some(c) = needs.host.class.as_deref()
        && !h.has_class(c)
    {
        return Some(format!("not flagged `{c}`"));
    }
    if let Probe::Failed(why) = &h.probe {
        return Some(format!("probe failed: {why}"));
    }
    None
}

/// Why rule 7 drops a door, and whether the reason is a full pool (a wait, not a fault).
fn budget_drop(snap: &Snapshot, d: &Door, req: &Request) -> Option<(String, bool)> {
    if d.quota_out {
        return Some(("is past its quota".into(), false));
    }
    let learned = d
        .fail_by_need
        .get(req.needs.need_class())
        .copied()
        .or(d.fail_rate);
    if let Some(f) = learned
        && f >= FAIL_HIGH
    {
        return Some((format!("fails {:.0}% of starts", f * 100.0), false));
    }
    let seats = snap.seats(&d.pool);
    if seats.full() {
        return Some((
            format!("{}/{}", seats.taken.unwrap_or(0), seats.cap.unwrap_or(0)),
            true,
        ));
    }
    if !req.exempt
        && let Some(cap) = seats.cap
        && snap.contended(&d.pool, &req.requester)
        && snap.held_by(&d.pool, &req.requester) >= (cap / 2).max(1)
    {
        return Some((
            format!(
                "contended: {} already holds {} of {cap}",
                req.requester,
                snap.held_by(&d.pool, &req.requester)
            ),
            true,
        ));
    }
    None
}

/// Free seat known, cache warm, self-hosted, price, most free, fastest, file rank, name.
type DoorKey = (u8, u8, u8, u64, usize, i64, usize, String);

fn door_key(snap: &Snapshot, d: &Door, warm: bool) -> DoorKey {
    let seats = snap.seats(&d.pool);
    let free = seats.free();
    (
        u8::from(free.is_none()),
        u8::from(!warm),
        u8::from(d.metered),
        (d.price.unwrap_or(0.0) * 1000.0) as u64,
        usize::MAX - free.unwrap_or(0),
        -(d.tps.unwrap_or(0.0).round() as i64),
        snap.rank(&d.name),
        d.name.to_ascii_lowercase(),
    )
}

fn spot_key(s: Spot) -> (i64, usize, String) {
    (
        -(s.spare().map_or(i64::MIN / 2, |x| (x * 100.0) as i64)),
        s.placed(),
        s.name().unwrap_or("").to_ascii_lowercase(),
    )
}

/// Two doors on different servers that rule 9 cannot honestly tell apart.
fn close_door(snap: &Snapshot, a: &Door, b: &Door, warm_a: bool, warm_b: bool) -> bool {
    if a.pool == b.pool {
        return a.name == b.name;
    }
    let (ka, kb) = (door_key(snap, a, warm_a), door_key(snap, b, warm_b));
    if (ka.0, ka.1, ka.2, ka.3, ka.4) != (kb.0, kb.1, kb.2, kb.3, kb.4) {
        return false;
    }
    match (a.tps, b.tps) {
        (Some(x), Some(y)) => (x - y).abs() <= TPS_MARGIN * x.max(y),
        (None, None) => true,
        _ => false,
    }
}

fn close_spot(a: Spot, b: Spot) -> bool {
    match (a.spare(), b.spare()) {
        (Some(x), Some(y)) => (x - y).abs() < SPARE_MARGIN && a.placed() == b.placed(),
        (None, None) => a.name() == b.name(),
        _ => false,
    }
}

fn same_spot(s: Spot, host: Option<&str>, snap: &Snapshot) -> bool {
    match (host_name(snap, s), host) {
        (None, None) => true,
        (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
        _ => false,
    }
}

/// A host that is this box is named as this box.
fn host_name(snap: &Snapshot, s: Spot) -> Option<String> {
    s.name()
        .filter(|n| !n.eq_ignore_ascii_case(&snap.local))
        .map(str::to_string)
}

fn cargo_jobs_for(needs: &Needs, s: Spot) -> Option<u32> {
    if needs.builds != Builds::Rust {
        return None;
    }
    let spare = s.spare()?.floor().max(0.0) as u32;
    let share = spare / (s.placed() as u32 + 1);
    Some(share.max(needs.jobs()).min(spare.max(needs.jobs())))
}

// Rule 8's clause for each way the tools end up on the machine instead of in a guest. A tap
// never made and a tap somebody else holds are different facts: a person waits out the second
// and never the first, and a `host` seat's idle tap is neither - it is the file's own answer.
const NO_TAP_WORDS: &str = ", no firecode tap on that box, so the tools run on the box itself";
const NO_FREE_WORDS: &str = ", no free firecode tap, so the tools run on the box itself";
const SEAT_HOST_WORDS: &str =
    ", [seat] default = \"host\", so the free firecode tap is left for another seat";

#[allow(clippy::too_many_arguments)]
fn placed(
    snap: &Snapshot,
    req: &Request,
    d: &Door,
    s: Spot,
    rule: Rule,
    by: DecidedBy,
    candidates: Vec<Candidate>,
    cargo_jobs: Option<u32>,
) -> Placed {
    let host = host_name(snap, s);
    // 8: seat-default - an interactive seat stays on the host; a headless one takes a VM where a
    // tap is free THERE and `[seat] default` wants a guest. A warm slot is an offer, not an
    // order: the file's word decides which seat takes it. An unread fact refuses nothing and
    // grants nothing, and `[seat] default` decides at the start wherever this one does not answer.
    let (ready, free) = match s {
        Spot::Host(h) => (h.vm_ready, h.vm_free),
        // This box's own VM facts are its `HostState` too, when `hosts.toml` names this machine.
        Spot::Here => match snap.host(&snap.local) {
            Some(h) => (h.vm_ready, h.vm_free),
            None => (None, None),
        },
    };
    // The answer and the clause that says WHY the tools run on the box rather than in a guest,
    // when they do. Only a headless seat gets one: a seat with a head was never going in a VM.
    let (vm, seat_words) = match req.seat {
        Seat::Interactive => (Some(false), ""),
        Seat::Headless => match (ready, free, req.seat_default) {
            // Never a tap on that box: nothing frees one by waiting, and firecode's own refusal
            // ("none, gone after a reboot") is the sentence a person has to see. A box that is
            // merely out of taps for THIS guest is told apart from it below.
            (Some(false), Some(0), _) => (Some(false), NO_TAP_WORDS),
            (Some(false), _, _) => (None, NO_TAP_WORDS),
            // Known-full is answered as the plain host rather than left unknown: `[seat] default`
            // would say `vm`, and the boot would wait minutes for a tap that is not coming.
            // Unknown taps refuse nothing.
            (_, Some(0), _) => (Some(false), NO_FREE_WORDS),
            // A warm slot only moves a seat that asked for one. A `host` seat leaves the tap for
            // somebody else: that is what its file said.
            (Some(true), _, SeatDefault::Vm) => (Some(true), ""),
            (Some(true), _, SeatDefault::Host) => (Some(false), SEAT_HOST_WORDS),
            (None, _, _) => (None, ""),
        },
    };
    let seats = snap.seats(&d.pool);
    let door_words = match (seats.free(), seats.cap) {
        (Some(f), Some(c)) => format!("{} {f}/{c} free", d.name),
        _ => format!("{} seats unknown", d.name),
    };
    let host_words = match s {
        Spot::Host(h) => match h.spare {
            Some(sp) => format!("{} {sp:.0} spare cores, ", h.name),
            None => format!("{}, ", h.name),
        },
        Spot::Here => String::new(),
    };
    let candidates = if candidates.is_empty() {
        vec![Candidate {
            door: d.name.clone(),
            host: host.clone(),
        }]
    } else {
        candidates
    };
    Placed {
        door: d.name.clone(),
        model: d.model.clone(),
        pool: d.pool.clone(),
        host,
        vm,
        rule,
        decided_by: by,
        why: format!("{}: {host_words}{door_words}{seat_words}", rule.name()),
        candidates,
        cargo_jobs,
        ladder_pick: None,
        brain: None,
    }
}

/// Re-place `base`, a close call, on one of its own candidates. `None` when `pick` is not one of
/// them or no longer names a door and a host in `snap`: an off-list pick never moves a start.
pub fn pick(
    snap: &Snapshot,
    req: &Request,
    base: &Placed,
    choice: &Candidate,
    by: DecidedBy,
) -> Option<Placed> {
    let same = |a: &Option<String>, b: &Option<String>| match (a, b) {
        (Some(x), Some(y)) => x.eq_ignore_ascii_case(y),
        (None, None) => true,
        _ => false,
    };
    let listed = base
        .candidates
        .iter()
        .find(|c| c.door.eq_ignore_ascii_case(&choice.door) && same(&c.host, &choice.host))?;
    let door = snap.door(&listed.door)?;
    let spot = match &listed.host {
        Some(h) => Spot::Host(snap.host(h)?),
        None if req.needs.asks_for_a_host(&snap.local) => Spot::Host(snap.host(&snap.local)?),
        None => Spot::Here,
    };
    let mut p = placed(
        snap,
        req,
        door,
        spot,
        base.rule,
        by,
        base.candidates.clone(),
        cargo_jobs_for(&req.needs, spot),
    );
    if p.door != base.door || !same(&p.host, &base.host) {
        p.ladder_pick = Some(Candidate {
            door: base.door.clone(),
            host: base.host.clone(),
        });
    }
    Some(p)
}
