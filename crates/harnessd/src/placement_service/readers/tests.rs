//! The readers against fixture copies of lab2x1's files and a fake fleet: the fleet facts come out
//! of the files as budgets and rules, and nothing is hardcoded.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Instant;

use letibot_placement::{Decision, Needs, Probe, Request, decide};
use letibot_provider::catalogue::Catalogue;
use letibot_tools::remote::{Host, Hosts};
use serde_json::json;

use super::*;

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("src/placement_service/fixtures")
        .join(name)
}

/// The fixtures, fake seat readings, fake probes and fake daemons. Counts the probes it is asked.
pub(crate) struct FakeFleet {
    pub taken: BTreeMap<String, usize>,
    pub probes: BTreeMap<String, Result<(u64, String), String>>,
    /// The firecode taps a probed box answers: `(taps, busy)`. A host absent here answers no tap
    /// line at all, which the readers keep as *unknown* rather than full.
    pub taps: BTreeMap<String, (u64, u64)>,
    /// What this box reads of its own taps with no ssh: `(taps, busy)`.
    pub own_taps: Option<(u64, u64)>,
    pub asked: Mutex<Vec<String>>,
    pub daemons: Vec<LiveDaemon>,
    pub counts: Option<Counts>,
    pub live: std::sync::Arc<Mutex<BTreeSet<String>>>,
}

impl FakeFleet {
    pub(crate) fn new() -> FakeFleet {
        let mut probes = BTreeMap::new();
        for (h, cores, load) in [
            ("lab1x1", 32, "12.0 11.0 10.0"),
            ("lab1x2", 32, "4.0 4.0 4.0"),
            ("lubuntu3", 16, "1.0 1.0 1.0"),
            ("lab2x1", 32, "28.0 28.0 28.0"),
        ] {
            probes.insert(h.to_string(), Ok((cores, load.to_string())));
        }
        probes.insert("xmg".into(), Err("ssh: connect timed out".into()));
        // lab1x1 has every tap held, lab1x2 has room, and lubuntu3 answers nothing about taps: the
        // three answers a start has to tell apart.
        let taps = [
            ("lab1x1".to_string(), (8, 8)),
            ("lab1x2".to_string(), (8, 2)),
            ("lab2x1".to_string(), (8, 3)),
        ]
        .into_iter()
        .collect();
        // Every self-hosted server answers, idle.
        let taken = [
            "http://192.168.1.79:8084",
            "http://127.0.0.1:8090",
            "http://192.168.1.163:8080",
            "http://192.168.1.168:8888",
        ]
        .into_iter()
        .map(|o| (o.to_string(), 0))
        .collect();
        FakeFleet {
            taken,
            probes,
            taps,
            own_taps: Some((8, 3)),
            asked: Mutex::new(Vec::new()),
            daemons: Vec::new(),
            counts: Some(Counts::default()),
            live: Default::default(),
        }
    }
}

impl Fleet for FakeFleet {
    fn local(&self) -> String {
        "lab2x1".into()
    }

    fn declared(&self) -> Declared {
        declared_doors(
            Some(&fixture("providers.toml")),
            &|_| None,
            &|p| p.name == "glm-coding",
            &Catalogue::default(),
        )
    }

    fn taken(&self, url: &str) -> Option<usize> {
        self.taken.get(&origin(url)).copied()
    }

    fn hosts(&self) -> (Hosts, PathBuf) {
        let f = fixture("hosts.toml");
        (Hosts::load_from(&f), f)
    }

    fn probe(&self, host: &Host) -> Probed {
        self.asked.lock().unwrap().push(host.name.clone());
        let (cores, load) = self
            .probes
            .get(&host.name)
            .cloned()
            .unwrap_or_else(|| Err("no such fake".into()))?;
        let (vm_taps, vm_busy) = match self.taps.get(&host.name) {
            Some((t, b)) => (Some(*t), Some(*b)),
            None => (None, None),
        };
        Ok(ProbeFacts {
            cores,
            load,
            vm_taps,
            vm_busy,
        })
    }

    /// Only the local box is read without ssh - which is what lets a start with no host need know
    /// this box's taps at all, and what leaves every other machine unknown.
    fn vm_facts(&self, host: &Host) -> ProbeFacts {
        if host.name != self.local() {
            return ProbeFacts::default();
        }
        match self.own_taps {
            Some((t, b)) => ProbeFacts {
                cores: 0,
                load: String::new(),
                vm_taps: Some(t),
                vm_busy: Some(b),
            },
            None => ProbeFacts::default(),
        }
    }

    fn daemons(&self) -> Vec<LiveDaemon> {
        self.daemons.clone()
    }

    fn counts(&self) -> Option<Counts> {
        self.counts.clone()
    }

    fn live_sessions(&self, sessions: &[String]) -> BTreeSet<String> {
        let live = self.live.lock().unwrap();
        sessions
            .iter()
            .filter(|s| live.contains(*s))
            .cloned()
            .collect()
    }
}

const DARWIN: &str = "http://192.168.1.79:8084";

#[test]
fn the_fleet_facts_are_read_from_the_files() {
    let f = FakeFleet::new();
    let s = snapshot(&f, true, &ProbeCache::default(), Instant::now());
    // darwin is a llama-router pool: four doors, one server, 6 seats.
    let pool: Vec<&str> = s
        .doors
        .iter()
        .filter(|d| d.pool == DARWIN)
        .map(|d| d.name.as_str())
        .collect();
    assert_eq!(
        pool,
        ["darwin", "darwin-fork", "darwin-fork-l1", "darwin-strata"]
    );
    assert_eq!(s.seats(DARWIN).cap, Some(6));
    assert_eq!(s.door("mia").unwrap().cap, Some(3));
    assert_eq!(s.door("deepseek41").unwrap().cap, Some(4));
    let qwen4 = s.door("qwen4").unwrap();
    assert_eq!(
        qwen4.pool, "http://192.168.1.163:8080",
        "qwen4 is its own door"
    );
    assert!(s.doors.iter().filter(|d| d.pool == qwen4.pool).count() == 1);
    let glm = s.door("glm-coding").expect("a keyed cloud door");
    assert!(glm.metered && glm.taken.is_none(), "glm-coding is cloud");
    assert_eq!(glm.model, "glm-5.4");
    assert!(
        s.door("deepseek").is_none(),
        "a metered door with no key is left out"
    );
    assert_eq!(s.default_door.as_deref(), Some("deepseek41"));
    assert_eq!(s.fallback, vec!["glm-coding".to_string()]);

    let lab1x1 = s.host("lab1x1").unwrap();
    assert_eq!(lab1x1.reserve, 4);
    assert_eq!(
        lab1x1.spare,
        Some(32.0 - 12.0 - 4.0),
        "spare = cores - load - reserve"
    );
    assert!(lab1x1.rust);
    assert_eq!(
        s.host("lubuntu3").unwrap().only_class().as_deref(),
        Some("deploy")
    );
    assert!(s.host("xmg").unwrap().out());
    assert!(s.files.hosts.ends_with("fixtures/hosts.toml"));
    assert!(s.files.providers.ends_with("fixtures/providers.toml"));
}

#[test]
fn the_fixture_fleet_places_by_the_operators_rules() {
    let f = FakeFleet::new();
    let s = snapshot(&f, true, &ProbeCache::default(), Instant::now());
    let req = |n: serde_json::Value| Request {
        needs: Needs::parse(&n).unwrap(),
        requester: "lab2x1/cc-a".into(),
        ..Request::default()
    };
    let Decision::Placed(p) = decide(&s, &req(json!({"builds": "rust", "jobs": 8}))) else {
        panic!("a build start places");
    };
    assert_eq!(
        p.host.as_deref(),
        Some("lab1x2"),
        "28 spare beats lab1x1's 16 after reserve"
    );
    let Decision::Placed(p) = decide(&s, &req(json!({"staging": "librechat"}))) else {
        panic!("a staging start places");
    };
    assert_eq!(
        p.host.as_deref(),
        Some("lubuntu3"),
        "lubuntu3 takes deploys only"
    );
    let Decision::Placed(p) = decide(&s, &req(json!({"window": "512k"}))) else {
        panic!("a 512k start places");
    };
    assert_eq!(p.door, "deepseek41");
    match decide(&s, &req(json!({"host": {"only": ["xmg"]}}))) {
        Decision::Refused { why, .. } => assert!(why.contains("xmg (flagged `out`)"), "{why}"),
        other => panic!("xmg is out: {other:?}"),
    }
}

#[test]
fn a_full_pool_is_read_from_the_servers_count() {
    let mut f = FakeFleet::new();
    f.taken.insert(DARWIN.into(), 6);
    f.taken.insert("http://127.0.0.1:8090".into(), 1);
    let s = snapshot(&f, false, &ProbeCache::default(), Instant::now());
    assert!(s.seats(DARWIN).full());
    assert_eq!(s.seats("http://127.0.0.1:8090").free(), Some(3));
}

#[test]
fn hosts_are_probed_only_on_demand_and_kept_for_a_minute() {
    let f = FakeFleet::new();
    let cache = ProbeCache::default();
    let s = snapshot(&f, false, &cache, Instant::now());
    assert!(f.asked.lock().unwrap().is_empty(), "no host need, no ssh");
    assert_eq!(s.host("lab1x1").unwrap().probe, Probe::NotAsked);
    let now = Instant::now();
    let s = snapshot(&f, true, &cache, now);
    let first = f.asked.lock().unwrap().len();
    assert_eq!(first, 5);
    assert!(matches!(&s.host("xmg").unwrap().probe, Probe::Failed(w) if w.contains("timed out")));
    snapshot(&f, true, &cache, now);
    assert_eq!(
        f.asked.lock().unwrap().len(),
        first,
        "a fresh probe is not asked again"
    );
    cache.forget("lab1x1");
    snapshot(&f, true, &cache, now);
    assert_eq!(f.asked.lock().unwrap().len(), first + 1);
}

#[test]
fn daemons_and_gates_are_counted_per_host() {
    let mut f = FakeFleet::new();
    f.daemons = vec![
        LiveDaemon {
            socket: "/run/a.sock".into(),
            placement: Some("host:lab1x2".into()),
        },
        LiveDaemon {
            socket: "/run/b.sock".into(),
            placement: Some("host".into()),
        },
    ];
    f.counts = Some(Counts {
        gates_on: ["lab1x1".to_string()].into(),
        sessions_per_door: BTreeMap::new(),
    });
    let s = snapshot(&f, false, &ProbeCache::default(), Instant::now());
    assert_eq!(s.host("lab1x2").unwrap().placed, 1);
    assert_eq!(s.host("lab2x1").unwrap().placed, 0);
    assert!(s.host("lab1x1").unwrap().gate_held);
    f.counts = None;
    let s = snapshot(&f, false, &ProbeCache::default(), Instant::now());
    assert!(
        !s.host("lab1x1").unwrap().gate_held,
        "an unreadable store never blocks"
    );
}

#[test]
fn a_vision_key_marks_a_self_hosted_door() {
    let dir = std::env::temp_dir().join(format!("letibot-placement-vision-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("providers.toml");
    std::fs::write(
        &file,
        "[provider.eyes]\nprotocol = \"chat-completions\"\nurl = \"http://10.0.0.9:8080/v1/chat/completions\"\nmodel = \"vl\"\nhosting = \"self\"\nwindow = 131072\nvision = true\n",
    )
    .unwrap();
    let d = declared_doors(Some(&file), &|_| None, &|_| false, &Catalogue::default());
    let eyes = d.doors.iter().find(|x| x.name == "eyes").expect("the door");
    assert!(eyes.vision && !eyes.metered);
    assert_eq!(eyes.window, Some(131_072));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn origin_is_scheme_host_and_port() {
    assert_eq!(
        origin("http://192.168.1.79:8084/v1/chat/completions"),
        DARWIN
    );
    assert_eq!(
        origin("https://api.z.ai/api/coding/paas/v4"),
        "https://api.z.ai"
    );
}

/// The VM facts a start needs to choose host-or-VM ride on the same probe as the load numbers:
/// the taps the box made, and how many of them carry a guest. A box that answers no tap lines is
/// unknown, not full, and unknown refuses nothing. `vm_ready` declines the box with no tap at all
/// and grants the one with a tap nobody holds; everything in between is left for `vm_free`.
#[test]
fn the_snapshot_carries_the_vm_facts_a_start_needs() {
    let f = FakeFleet::new();
    let s = snapshot(&f, true, &ProbeCache::default(), Instant::now());
    let full = s.host("lab1x1").unwrap();
    assert_eq!(full.vm_free, Some(0), "8 taps, every one with carrier");
    assert_eq!(
        full.vm_ready, None,
        "a box with taps and none free is not an offer of a guest"
    );
    let room = s.host("lab1x2").unwrap();
    assert_eq!(room.vm_free, Some(6));
    assert_eq!(
        room.vm_ready,
        Some(true),
        "8 taps, 2 held: a warm slot is a real fact, and rule 8 needs the seat's file to use it"
    );
    let quiet = s.host("lubuntu3").unwrap();
    assert_eq!(quiet.vm_ready, None, "no tap lines, no answer");
    assert_eq!(quiet.vm_free, None);

    // The box whose `/sys/class/net` holds no `fccode*` at all is the one fact that must move a
    // headless start off a guest here, rather than leave it for `[seat] default` to answer.
    let mut dry = FakeFleet::new();
    dry.taps.insert("lubuntu3".to_string(), (0, 0));
    let d = snapshot(&dry, true, &ProbeCache::default(), Instant::now());
    let none = d.host("lubuntu3").unwrap();
    assert_eq!(none.vm_ready, Some(false), "no tap was ever made here");
    assert_eq!(none.vm_free, Some(0));

    // The ladder uses the fact: a headless start that must run on the full box runs on the box.
    let Decision::Placed(p) = decide(
        &s,
        &Request {
            needs: Needs::parse(&json!({"host": {"only": ["lab1x1"]}})).unwrap(),
            requester: "lab2x1/cc-a".into(),
            ..Request::default()
        },
    ) else {
        panic!("lab1x1 takes the start");
    };
    assert_eq!(p.placement(), "host:lab1x1", "{:?}", p.why);
    assert!(p.why.contains("no free firecode tap"), "{}", p.why);

    // And the same fact the other way: the box with room takes a `vm` seat's start into a guest,
    // and leaves a `host` seat's start on the machine.
    let on = |seat_default| {
        let mut r = Request {
            needs: Needs::parse(&json!({"host": {"only": ["lab1x2"]}})).unwrap(),
            requester: "lab2x1/cc-a".into(),
            ..Request::default()
        };
        r.seat_default = seat_default;
        decide(&s, &r)
    };
    assert!(
        matches!(&on(letibot_placement::SeatDefault::Vm), Decision::Placed(p) if p.placement() == "vm:lab1x2"),
        "a warm slot and a file that wants a guest: {:?}",
        on(letibot_placement::SeatDefault::Vm)
    );
    assert!(
        matches!(&on(letibot_placement::SeatDefault::Host), Decision::Placed(p) if p.placement() == "host:lab1x2"),
        "the same warm slot, and the file says the machine: {:?}",
        on(letibot_placement::SeatDefault::Host)
    );
}

/// An unread busy count is not the same fact as nothing held. The decline may lean on `vm_free`,
/// which treats it as zero because an unknown box refuses nothing; a GRANT may not, or the ladder
/// would promise a guest a tap that may already carry one and the start would wait minutes to die
/// in `firecode up`.
#[test]
fn a_grant_needs_the_busy_count_read_and_not_the_taps_alone() {
    let read = |vm_taps, vm_busy| ProbeFacts {
        cores: 0,
        load: String::new(),
        vm_taps,
        vm_busy,
    };
    assert_eq!(read(Some(8), Some(2)).vm_free_known(), Some(6));
    assert_eq!(read(Some(8), Some(8)).vm_free_known(), Some(0));
    assert_eq!(
        read(Some(8), None).vm_free_known(),
        None,
        "taps with no busy count are not an offer"
    );
    assert_eq!(read(None, Some(0)).vm_free_known(), None);
    // The decline's own measure is unchanged: an unknown busy count holds nothing back.
    assert_eq!(read(Some(8), None).vm_free(), Some(8));
    assert_eq!(read(None, Some(3)).vm_free(), None);
}

/// A start that names no host need runs on this box and pays no ssh - and still knows this box's
/// taps, because the box reads its own `/sys/class/net`.
#[test]
fn the_local_boxs_vm_facts_are_read_without_a_probe() {
    let f = FakeFleet::new();
    let s = snapshot(&f, false, &ProbeCache::default(), Instant::now());
    assert_eq!(
        s.host("lab2x1").unwrap().vm_free,
        Some(5),
        "8 taps, 3 with carrier, read with no ssh"
    );
    assert_eq!(
        s.host("lab2x1").unwrap().vm_ready,
        Some(true),
        "this box read its own taps, so it offers a guest to a seat whose file wants one"
    );
    assert_eq!(
        s.host("lab1x2").unwrap().vm_free,
        None,
        "a machine nobody probed is unknown, not full"
    );
    assert!(
        f.asked.lock().unwrap().is_empty(),
        "no host need, no probe: {:?}",
        *f.asked.lock().unwrap()
    );
}
