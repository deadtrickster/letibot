//! The ladder on hand-built snapshots: each rule, the order, refusal by name, the tie-break.

use serde_json::json;

use crate::queue::LEASE_GRACE_MS;
use crate::*;

const DARWIN: &str = "http://192.168.1.79:8084";

fn door(name: &str, pool: &str, window: u64, cap: Option<usize>) -> Door {
    Door {
        name: name.into(),
        model: name.into(),
        pool: pool.into(),
        window: Some(window),
        cap,
        taken: cap.map(|_| 0),
        price: Some(0.0),
        ..Door::default()
    }
}

fn host(name: &str, spare: f64) -> HostState {
    HostState {
        name: name.into(),
        cores: Some(32),
        spare: Some(spare),
        probe: Probe::Ok,
        ..HostState::default()
    }
}

/// The fleet as lab2x1's files declare it, plus the two flags the operator's rules need.
fn fleet() -> Snapshot {
    let mut glm = door("glm-coding", "https://api.z.ai", 200_000, None);
    glm.metered = true;
    glm.price = Some(2.2);
    glm.taken = None;
    let mut qwen4 = door("qwen4", "http://192.168.1.163:8080", 262_144, None);
    qwen4.taken = None;
    let mut lab1x1 = host("lab1x1", 12.0);
    lab1x1.rust = true;
    lab1x1.reserve = 4;
    let mut lab1x2 = host("lab1x2", 20.0);
    lab1x2.rust = true;
    let mut lubuntu3 = host("lubuntu3", 8.0);
    lubuntu3.flags = vec!["deploy-only".into()];
    let mut xmg = host("xmg", 30.0);
    xmg.flags = vec!["out".into()];
    xmg.rust = true;
    Snapshot {
        local: "lab2x1".into(),
        doors: vec![
            door("darwin", DARWIN, 262_144, None),
            door("darwin-strata", DARWIN, 262_144, Some(2)),
            door("darwin-fork", DARWIN, 262_144, Some(2)),
            door("darwin-fork-l1", DARWIN, 262_144, Some(2)),
            door("deepseek41", "http://127.0.0.1:8090", 524_288, Some(4)),
            door("mia", "http://192.168.1.168:8888", 500_000, Some(3)),
            qwen4,
            glm,
        ],
        hosts: vec![host("lab2x1", 4.0), lab1x1, lab1x2, lubuntu3, xmg],
        files: Files {
            providers: "/cfg/providers.toml".into(),
            hosts: "/cfg/hosts.toml".into(),
        },
        default_door: Some("deepseek41".into()),
        fallback: vec!["glm-coding".into()],
        ..Snapshot::default()
    }
}

fn req(needs: serde_json::Value) -> Request {
    Request {
        needs: Needs::parse(&needs).expect("needs parse"),
        requester: "lab2x1/cc-a".into(),
        ..Request::default()
    }
}

fn placed(d: Decision) -> Placed {
    match d {
        Decision::Placed(p) => p,
        other => panic!("expected a placement, got {other:?}"),
    }
}

#[test]
fn an_unknown_need_is_refused_by_name() {
    let e = Needs::parse(&json!({"windw": 1})).unwrap_err();
    assert!(e.contains("`needs.windw` is not a need"), "{e}");
    let e = Needs::parse(&json!({"host": {"onyl": ["a"]}})).unwrap_err();
    assert!(e.contains("`needs.host.onyl`"), "{e}");
}

#[test]
fn a_model_or_a_vm_in_needs_is_refused_as_a_pin() {
    for k in ["model", "vm"] {
        let e = Needs::parse(&json!({ k: "x" })).unwrap_err();
        assert!(e.contains(&format!("`needs.{k}` is refused")), "{e}");
    }
    let e = Needs::parse(&json!({"host": "lab1x1"})).unwrap_err();
    assert!(e.contains("a bare name is a pin"), "{e}");
}

#[test]
fn needs_parse_every_shape_the_design_shows() {
    let n = Needs::parse(&json!({
        "window": "512k", "vision": true, "builds": "rust", "jobs": 8,
        "host": {"only": ["lab1x1"], "avoid": ["lab2x1"], "class": "deploy"},
        "priority": "interactive", "by": "2026-12-24T08:00Z"
    }))
    .unwrap();
    assert_eq!(n.window, Some(524_288));
    assert!(n.vision);
    assert_eq!(n.builds, Builds::Rust);
    assert_eq!(n.jobs(), 8);
    assert_eq!(n.host.only, vec!["lab1x1"]);
    assert_eq!(n.priority, Priority::Interactive);
    assert_eq!(n.by_ms, Some(1_798_099_200_000));
    let e = Needs::parse(&json!({"builds": "rust", "staging": "librechat"})).unwrap_err();
    assert!(e.contains("never a build host"), "{e}");
}

#[test]
fn an_only_that_names_no_host_is_refused_naming_the_file() {
    let n = Needs::parse(&json!({"host": {"only": ["lab9"]}})).unwrap();
    let e = n.validate(&fleet()).unwrap_err();
    assert!(e.contains("/cfg/hosts.toml has no such host"), "{e}");
    assert!(e.contains("lab1x1"), "lists the known names: {e}");
}

#[test]
fn the_ladder_is_the_designs_order() {
    let names: Vec<&str> = Rule::ORDER.iter().map(|r| r.name()).collect();
    assert_eq!(
        names,
        [
            "operator_pinned",
            "sticky",
            "host-hard",
            "builds-rust",
            "staging",
            "vision",
            "window",
            "budget",
            "seat-default",
            "cheapest-fit",
            "default"
        ]
    );
}

#[test]
fn an_operator_pin_is_not_placed() {
    let mut r = req(json!({}));
    r.pinned = true;
    assert_eq!(decide(&fleet(), &r), Decision::Pinned);
}

#[test]
fn no_needs_stays_on_this_box_and_takes_the_free_self_hosted_door() {
    let p = placed(decide(&fleet(), &req(json!({}))));
    assert_eq!(p.host, None, "no host need: tools on this box");
    assert!(
        !p.door.starts_with("glm"),
        "a free self-hosted seat beats a metered one"
    );
    assert_eq!(p.placement(), "host");
}

#[test]
fn builds_rust_takes_a_build_host_with_spare_and_never_an_out_one() {
    let p = placed(decide(&fleet(), &req(json!({"builds": "rust", "jobs": 8}))));
    assert_eq!(
        p.host.as_deref(),
        Some("lab1x2"),
        "most spare among build hosts; xmg is out"
    );
    assert_eq!(p.cargo_jobs, Some(20));
    let mut s = fleet();
    s.hosts[2].gate_held = true;
    let p = placed(decide(&s, &req(json!({"builds": "rust", "jobs": 8}))));
    assert_eq!(
        p.host.as_deref(),
        Some("lab1x1"),
        "a host holding the gate slot is skipped"
    );
    assert_eq!(p.rule, Rule::BuildsRust, "one host left names the rule");
}

#[test]
fn builds_rust_waits_for_spare_and_refuses_with_no_build_host() {
    let d = decide(&fleet(), &req(json!({"builds": "rust", "jobs": 24})));
    match d {
        Decision::Wait { rule, why, .. } => {
            assert_eq!(rule, Rule::BuildsRust);
            assert!(why.contains("lab1x1 12.0 spare"), "{why}");
        }
        other => panic!("{other:?}"),
    }
    let mut s = fleet();
    for h in &mut s.hosts {
        h.rust = false;
    }
    match decide(&s, &req(json!({"builds": "rust"}))) {
        Decision::Refused { rule, why } => {
            assert_eq!(rule, Rule::BuildsRust);
            assert!(why.contains("/cfg/hosts.toml"), "{why}");
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_deploy_only_host_takes_staging_and_nothing_else() {
    let p = placed(decide(&fleet(), &req(json!({"staging": "librechat"}))));
    assert_eq!(p.host.as_deref(), Some("lubuntu3"));
    assert_eq!(p.rule, Rule::Staging);
    let p = placed(decide(
        &fleet(),
        &req(json!({"host": {"avoid": ["lab2x1"]}})),
    ));
    assert_ne!(
        p.host.as_deref(),
        Some("lubuntu3"),
        "deploy-only takes no other start"
    );
    assert_ne!(p.host.as_deref(), Some("xmg"), "an out host takes nothing");
}

#[test]
fn host_hard_refuses_by_name_when_nothing_is_left() {
    match decide(&fleet(), &req(json!({"host": {"only": ["xmg"]}}))) {
        Decision::Refused { rule, why } => {
            assert_eq!(rule, Rule::HostHard);
            assert!(why.contains("xmg (flagged `out`)"), "{why}");
            assert!(why.contains("/cfg/hosts.toml"), "{why}");
        }
        other => panic!("{other:?}"),
    }
    let mut s = fleet();
    s.hosts[1].probe = Probe::Failed("ssh refused".into());
    match decide(&s, &req(json!({"host": {"only": ["lab1x1"]}}))) {
        Decision::Refused { why, .. } => {
            assert!(why.contains("probe failed: ssh refused"), "{why}")
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn window_and_vision_refuse_naming_the_providers_file() {
    match decide(&fleet(), &req(json!({"window": "1m"}))) {
        Decision::Refused { rule, why } => {
            assert_eq!(rule, Rule::Window);
            assert!(why.contains("/cfg/providers.toml"), "{why}");
            assert!(why.contains("largest declared is 512k"), "{why}");
        }
        other => panic!("{other:?}"),
    }
    match decide(&fleet(), &req(json!({"vision": true}))) {
        Decision::Refused { rule, .. } => assert_eq!(rule, Rule::Vision),
        other => panic!("{other:?}"),
    }
    let mut s = fleet();
    s.doors[7].vision = true;
    let p = placed(decide(&s, &req(json!({"vision": true}))));
    assert_eq!((p.door.as_str(), p.rule), ("glm-coding", Rule::Vision));
}

#[test]
fn a_512k_window_goes_to_the_only_door_that_has_one() {
    let p = placed(decide(&fleet(), &req(json!({"window": 524288}))));
    assert_eq!(p.door, "deepseek41");
    assert_eq!(p.rule, Rule::Window);
}

#[test]
fn a_router_pool_is_one_door_of_summed_seats() {
    let s = fleet();
    assert_eq!(
        s.seats(DARWIN),
        Seats {
            cap: Some(6),
            taken: Some(0)
        }
    );
    let mut s = fleet();
    for d in s.doors.iter_mut().filter(|d| d.pool == DARWIN) {
        d.taken = Some(6);
    }
    let p = placed(decide(&s, &req(json!({}))));
    assert!(
        !p.door.starts_with("darwin"),
        "a full pool is skipped whole: {}",
        p.door
    );
}

#[test]
fn a_full_fleet_waits_on_the_pools_it_fits() {
    let mut s = fleet();
    for d in &mut s.doors {
        if d.cap.is_some() {
            d.taken = d.cap;
        }
    }
    match decide(&s, &req(json!({"window": "512k"}))) {
        Decision::Wait { rule, why, pools } => {
            assert_eq!(rule, Rule::Budget);
            assert_eq!(pools, vec!["http://127.0.0.1:8090".to_string()]);
            assert!(why.contains("deepseek41 4/4"), "{why}");
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_door_past_quota_or_failing_is_dropped() {
    let mut s = fleet();
    s.doors
        .retain(|d| d.name == "deepseek41" || d.name == "mia");
    s.doors[0].quota_out = true;
    let p = placed(decide(&s, &req(json!({}))));
    assert_eq!(p.door, "mia");
    s.doors[1].fail_rate = Some(0.6);
    match decide(&s, &req(json!({}))) {
        Decision::Wait { why, .. } => {
            assert!(
                why.contains("past its quota") && why.contains("fails 60%"),
                "{why}"
            )
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn the_contention_cap_stops_one_requester_taking_a_contended_door() {
    let mut s = fleet();
    s.doors.retain(|d| d.name == "mia");
    s.held
        .insert(s.doors[0].pool.clone(), vec!["lab2x1/cc-a".into()]);
    // Nobody else waits: no cap.
    let p = placed(decide(&s, &req(json!({}))));
    assert_eq!(p.door, "mia");
    s.waiters
        .entry(s.doors[0].pool.clone())
        .or_default()
        .insert("lab2x1/cc-b".into());
    match decide(&s, &req(json!({}))) {
        Decision::Wait { why, .. } => assert!(why.contains("contended"), "{why}"),
        other => panic!("{other:?}"),
    }
    let mut operator = req(json!({}));
    operator.exempt = true;
    assert!(
        matches!(decide(&s, &operator), Decision::Placed(_)),
        "the operator is exempt"
    );
}

#[test]
fn sticky_keeps_the_door_until_a_rule_moves_it() {
    let mut r = req(json!({}));
    r.sticky = Some(Sticky {
        door: "mia".into(),
        host: None,
    });
    let p = placed(decide(&fleet(), &r));
    assert_eq!((p.door.as_str(), p.rule), ("mia", Rule::Sticky));
    r.needs = Needs::parse(&json!({"window": "512k"})).unwrap();
    let p = placed(decide(&fleet(), &r));
    assert_eq!(p.door, "deepseek41", "mia's 500k is under the window asked");
}

#[test]
fn cheapest_fit_prefers_the_default_door_among_equals_and_breaks_ties_by_name() {
    let mut s = fleet();
    s.doors
        .retain(|d| d.name == "darwin-fork" || d.name == "deepseek41");
    for d in &mut s.doors {
        d.cap = Some(2);
    }
    let p = placed(decide(&s, &req(json!({}))));
    assert_eq!(p.door, "deepseek41", "[default] ranks first");
    let mut shuffled = s.clone();
    shuffled.doors.reverse();
    shuffled.hosts.reverse();
    assert_eq!(
        placed(decide(&shuffled, &req(json!({})))).door,
        p.door,
        "order-free"
    );
    s.default_door = None;
    let a = placed(decide(&s, &req(json!({}))));
    s.doors.reverse();
    let b = placed(decide(&s, &req(json!({}))));
    assert_eq!(
        a.door, b.door,
        "a tie is broken by name, whatever the file order"
    );
}

#[test]
fn a_close_call_between_servers_is_the_defaults_with_candidates() {
    let mut s = fleet();
    s.doors
        .retain(|d| d.name == "darwin-spark1" || d.name == "darwin-spark2");
    s.doors = vec![
        door(
            "darwin-spark1",
            "http://192.168.1.168:18091",
            262_144,
            Some(2),
        ),
        door(
            "darwin-spark2",
            "http://192.168.1.169:18091",
            262_144,
            Some(2),
        ),
    ];
    let p = placed(decide(&s, &req(json!({}))));
    assert_eq!(p.decided_by, DecidedBy::Default);
    assert_eq!(p.rule, Rule::Default);
    assert_eq!(
        p.door, "darwin-spark1",
        "rule 9's winner stands until qwen4"
    );
    assert_eq!(p.candidates.len(), 2);
    s.doors[1].taken = Some(1);
    let p = placed(decide(&s, &req(json!({}))));
    assert_eq!(
        p.decided_by,
        DecidedBy::Ladder,
        "more free seats is not close"
    );
    assert_eq!(p.rule, Rule::CheapestFit);
}

#[test]
fn seat_default_keeps_an_interactive_seat_on_the_host_and_a_headless_one_in_a_ready_vm() {
    let mut s = fleet();
    s.hosts[0].vm_ready = Some(true);
    let p = placed(decide(&s, &req(json!({}))));
    assert_eq!(p.placement(), "vm");
    let mut r = req(json!({}));
    r.seat = Seat::Interactive;
    assert_eq!(placed(decide(&s, &r)).placement(), "host");
    s.hosts[0].vm_ready = None;
    assert_eq!(
        placed(decide(&s, &req(json!({})))).vm,
        None,
        "unknown: [seat] default decides"
    );
}

/// The gap rule 8 left open: `vm_ready` alone granted a guest, so a seat whose file says
/// `[seat] default = "host"` booted one anyway and the readers could never fill the fact. A warm
/// slot is an offer; the file's word is the answer - on this box and on a named one.
#[test]
fn a_warm_vm_slot_is_taken_only_by_a_seat_whose_file_wants_a_guest() {
    let mut s = fleet();
    s.hosts[0].vm_ready = Some(true);
    s.hosts[0].vm_free = Some(2);

    // `[seat] default = "vm"`, which is the key's default and `Request`'s: the warm tap is taken.
    let p = placed(decide(&s, &req(json!({}))));
    assert_eq!(p.placement(), "vm");
    assert!(
        !p.why.contains("firecode tap"),
        "nothing ran out: {:?}",
        p.why
    );

    // The same box and the same free tap, and a `host` seat stays on the box.
    let mut r = req(json!({}));
    r.seat_default = SeatDefault::Host;
    let p = placed(decide(&s, &r));
    assert_eq!(
        p.placement(),
        "host",
        "a free tap does not move a host seat"
    );
    assert!(p.why.contains("[seat] default"), "{:?}", p.why);

    // The same fact about a box the needs name.
    let lab1x1 = s
        .hosts
        .iter_mut()
        .find(|h| h.name == "lab1x1")
        .expect("the fixture fleet has lab1x1");
    lab1x1.vm_ready = Some(true);
    lab1x1.vm_free = Some(1);
    let on = |d: SeatDefault| {
        let mut r = req(json!({"host": {"only": ["lab1x1"]}}));
        r.seat_default = d;
        placed(decide(&s, &r))
    };
    assert_eq!(on(SeatDefault::Vm).placement(), "vm:lab1x1");
    assert_eq!(
        on(SeatDefault::Host).placement(),
        "host:lab1x1",
        "the file's word, not the tap's"
    );

    // A seat with a head is untouched by either: no card could be answered in a guest.
    let mut r = req(json!({}));
    r.seat = Seat::Interactive;
    r.seat_default = SeatDefault::Vm;
    assert_eq!(placed(decide(&s, &r)).placement(), "host");

    // And a box with no free tap still answers the host for a `vm` seat with the SHORTAGE named:
    // which fact moved the start is the one a person acts on.
    s.hosts[0].vm_free = Some(0);
    let p = placed(decide(&s, &req(json!({}))));
    assert_eq!(p.placement(), "host");
    assert!(p.why.contains("no free firecode tap"), "{:?}", p.why);
    assert!(
        !p.why.contains("[seat] default"),
        "the shortage moved it, not the file: {:?}",
        p.why
    );
}

/// Firecode being ready is one fact; having a tap free for THIS guest is another. A box whose
/// every tap carries a guest - live, or one that died without giving it back - has no VM for
/// this start, so the ladder says the plain host and names which shortage it is. Taps nobody read
/// are not a shortage and refuse nothing: the ready box keeps rule 8's answer, as it does above.
#[test]
fn a_headless_seat_takes_no_vm_where_no_tap_is_free() {
    let mut s = fleet();
    s.hosts[0].vm_ready = Some(true);
    s.hosts[0].vm_free = Some(0);
    let p = placed(decide(&s, &req(json!({}))));
    assert_eq!(
        p.placement(),
        "host",
        "every tap is held: here, not in a guest"
    );
    assert!(p.why.contains("no free firecode tap"), "{:?}", p.why);

    s.hosts[0].vm_free = Some(1);
    assert_eq!(placed(decide(&s, &req(json!({})))).placement(), "vm");

    // Not read is not the same fact as held: with nothing to decline, rule 8 answers as it did
    // before the taps were counted.
    s.hosts[0].vm_free = None;
    assert_eq!(placed(decide(&s, &req(json!({})))).vm, Some(true));

    // The same fact about the box the start is placed on, not only about this one.
    s.hosts[0].vm_free = None;
    let lab1x1 = s
        .hosts
        .iter_mut()
        .find(|h| h.name == "lab1x1")
        .expect("the fixture fleet has lab1x1");
    lab1x1.vm_ready = Some(true);
    lab1x1.vm_free = Some(0);
    let mut on = |free: Option<usize>| {
        s.hosts
            .iter_mut()
            .find(|h| h.name == "lab1x1")
            .unwrap()
            .vm_free = free;
        placed(decide(&s, &req(json!({"host": {"only": ["lab1x1"]}}))))
    };
    let p = on(Some(0));
    assert_eq!(p.placement(), "host:lab1x1");
    assert!(p.why.contains("no free firecode tap"), "{:?}", p.why);
    assert_eq!(on(Some(3)).placement(), "vm:lab1x1");

    // The box with no tap at all is told apart from the one that is merely full: a person can
    // wait out a held tap and never waits out one that was never made.
    {
        let none = s
            .hosts
            .iter_mut()
            .find(|h| h.name == "lab1x1")
            .expect("the fixture fleet has lab1x1");
        none.vm_ready = Some(false);
        none.vm_free = Some(0);
    }
    let p = placed(decide(&s, &req(json!({"host": {"only": ["lab1x1"]}}))));
    assert_eq!(p.placement(), "host:lab1x1");
    assert!(
        p.why.contains("no firecode tap on that box"),
        "not a shortage anything frees: {:?}",
        p.why
    );
}

/// A seat with a head is never put in a VM, free taps or not: no card could be answered
/// there. The tap fact does not override that, and does not get to explain the answer either.
#[test]
fn an_interactive_seat_stays_on_the_host_though_a_tap_is_free() {
    let mut s = fleet();
    s.hosts[0].vm_ready = Some(true);
    s.hosts[0].vm_free = Some(4);
    let mut r = req(json!({}));
    r.seat = Seat::Interactive;
    assert_eq!(placed(decide(&s, &r)).placement(), "host");

    // And a full box says nothing about taps to a seat that was never going in one.
    s.hosts[0].vm_free = Some(0);
    let p = placed(decide(&s, &r));
    assert_eq!(p.placement(), "host");
    assert!(
        !p.why.contains("firecode tap"),
        "the shortage is not why a seat with a head runs here: {:?}",
        p.why
    );
}

#[test]
fn fitting_pools_names_every_server_a_start_could_wait_on() {
    let pools = ladder::fitting_pools(&fleet(), &req(json!({"window": "400k"})));
    assert_eq!(
        pools,
        vec![
            "http://127.0.0.1:8090".to_string(),
            "http://192.168.1.168:8888".to_string()
        ]
    );
}

// --- the queue (P4) ---

fn one_door(cap: usize) -> Snapshot {
    let mut s = fleet();
    s.doors.retain(|d| d.name == "mia");
    s.doors[0].cap = Some(cap);
    s
}

fn by(requester: &str, needs: serde_json::Value) -> Request {
    Request {
        requester: requester.into(),
        ..req(needs)
    }
}

fn placed_hold(o: Offer) -> String {
    match o {
        Offer::Placed { hold, .. } => hold,
        other => panic!("expected a placement, got {other:?}"),
    }
}

fn queued_hold(o: Offer) -> (String, usize) {
    match o {
        Offer::Queued { hold, position, .. } => (hold, position),
        other => panic!("expected a queued start, got {other:?}"),
    }
}

#[test]
fn two_requesters_on_one_door_take_turns_as_seats_free() {
    let s = one_door(2);
    let mut q = Queue::new();
    let a1 = placed_hold(q.offer(&s, by("A", json!({})), 0).0);
    let a2 = placed_hold(q.offer(&s, by("A", json!({})), 0).0);
    q.bind(&a1, "s-a1");
    q.bind(&a2, "s-a2");
    let (a3, pos) = queued_hold(q.offer(&s, by("A", json!({})), 1).0);
    assert_eq!(pos, 1);
    let (b1, pos) = queued_hold(q.offer(&s, by("B", json!({})), 2).0);
    assert_eq!(pos, 2);
    let (b2, _) = queued_hold(q.offer(&s, by("B", json!({})), 3).0);

    // A's first session closes: B holds none and waits, so the seat is B's, not A's older start.
    assert!(q.closed("s-a1"));
    let ev = q.wake(&s, 10);
    assert_eq!(
        ev,
        vec![Event::Granted {
            hold: b1.clone(),
            requester: "B".into()
        }]
    );
    q.bind(&b1, "s-b1");
    assert!(q.hold(&a3).unwrap().is_queued());

    // The next seat goes round: A's turn.
    assert!(q.closed("s-a2"));
    let ev = q.wake(&s, 20);
    assert_eq!(
        ev,
        vec![Event::Granted {
            hold: a3.clone(),
            requester: "A".into()
        }]
    );
    q.bind(&a3, "s-a3");
    assert!(
        q.hold(&b2).unwrap().is_queued(),
        "full again: B's second waits"
    );
}

#[test]
fn a_queued_start_is_released_by_a_session_closing() {
    let s = one_door(1);
    let mut q = Queue::new();
    let a = placed_hold(q.offer(&s, by("A", json!({})), 0).0);
    q.bind(&a, "s-a");
    let (b, _) = queued_hold(q.offer(&s, by("B", json!({})), 1).0);
    assert!(q.wake(&s, 2).is_empty(), "nothing frees while s-a runs");
    let live: std::collections::BTreeSet<String> = ["s-other".to_string()].into();
    assert_eq!(q.close_sessions(&live), 1, "s-a is not live any more");
    assert_eq!(q.ended(&a), Some("its session closed"));
    let ev = q.wake(&s, 3);
    assert_eq!(
        ev,
        vec![Event::Granted {
            hold: b.clone(),
            requester: "B".into()
        }]
    );
    assert!(matches!(
        q.hold(&b).unwrap().state,
        HoldState::Placed { .. }
    ));
}

#[test]
fn a_newcomer_never_takes_a_seat_a_waiter_fits() {
    let s = one_door(1);
    let mut q = Queue::new();
    let a = placed_hold(q.offer(&s, by("A", json!({})), 0).0);
    q.bind(&a, "s-a");
    let (b, _) = queued_hold(q.offer(&s, by("B", json!({})), 1).0);
    q.closed("s-a");
    // C arrives before any wake: the offer wakes the queue first, so B gets the seat.
    let (o, ev) = q.offer(&s, by("C", json!({})), 2);
    assert_eq!(
        ev,
        vec![Event::Granted {
            hold: b,
            requester: "B".into()
        }]
    );
    assert!(matches!(o, Offer::Queued { .. }), "{o:?}");
}

#[test]
fn no_head_of_line_blocking_and_interactive_goes_first() {
    let mut s = fleet();
    for d in s.doors.iter_mut().filter(|d| d.name == "deepseek41") {
        d.taken = Some(4);
    }
    let mut q = Queue::new();
    let (big, _) = queued_hold(q.offer(&s, by("A", json!({"window": "512k"})), 0).0);
    let small = q.offer(&s, by("B", json!({})), 1).0;
    assert!(
        matches!(small, Offer::Placed { .. }),
        "a start that fits runs past a 512k waiter"
    );
    let (later, _) = queued_hold(
        q.offer(
            &s,
            by("C", json!({"window": "512k", "priority": "interactive"})),
            2,
        )
        .0,
    );
    assert_eq!(q.position(&later), Some(1), "interactive before batch");
    assert_eq!(q.position(&big), Some(2));
}

#[test]
fn the_sweep_lapses_what_nobody_holds_and_tells_an_overdue_start_once() {
    let s = one_door(1);
    let mut q = Queue::new();
    let a = placed_hold(q.offer(&s, by("A", json!({})), 0).0);
    let (b, _) = queued_hold(
        q.offer(&s, by("B", json!({"by": "1970-01-01T00:00:10Z"})), 1)
            .0,
    );
    let ev = q.sweep(10_000);
    assert_eq!(ev.len(), 1);
    assert!(matches!(&ev[0], Event::Overdue { hold, .. } if *hold == b));
    assert!(q.sweep(10_001).is_empty(), "told once");
    q.touch(&b, 50_000);
    let ev = q.sweep(LEASE_GRACE_MS + 1);
    assert!(
        matches!(&ev[..], [Event::Lapsed { hold, .. }] if *hold == a),
        "a placed start never bound lapses: {ev:?}"
    );
    let ev = q.sweep(50_000 + LEASE_GRACE_MS);
    assert!(
        matches!(&ev[..], [Event::Lapsed { hold, .. }] if *hold == b),
        "{ev:?}"
    );
    assert_eq!(q.ended(&b), Some("nobody waited on it within the grace"));
}

#[test]
fn a_cancelled_hold_says_so_to_a_late_reader() {
    let s = one_door(1);
    let mut q = Queue::new();
    let a = placed_hold(q.offer(&s, by("A", json!({})), 0).0);
    assert!(q.cancel(&a));
    assert!(q.hold(&a).is_none());
    assert_eq!(q.ended(&a), Some("cancelled by its requester"));
    assert!(!q.cancel(&a));
}

// --- learned rates, qwen4's pick and moves (P5-P7) ---

fn close_call() -> (Snapshot, Request, Placed) {
    let mut s = fleet();
    s.doors = vec![
        door(
            "darwin-spark1",
            "http://192.168.1.168:18091",
            262_144,
            Some(2),
        ),
        door(
            "darwin-spark2",
            "http://192.168.1.169:18091",
            262_144,
            Some(2),
        ),
    ];
    let r = req(json!({}));
    let p = placed(decide(&s, &r));
    assert_eq!(p.decided_by, DecidedBy::Default);
    (s, r, p)
}

#[test]
fn the_need_class_is_the_most_specific_need() {
    let class = |v| Needs::parse(&v).unwrap().need_class();
    assert_eq!(class(json!({"builds": "rust", "vision": true})), "build");
    assert_eq!(class(json!({"staging": "librechat"})), "staging");
    assert_eq!(class(json!({"vision": true, "window": "512k"})), "vision");
    assert_eq!(class(json!({"window": "512k"})), "window");
    assert_eq!(class(json!({})), "plain");
}

#[test]
fn a_door_failing_one_need_class_is_dropped_for_that_class_only() {
    let mut s = fleet();
    s.doors
        .retain(|d| d.name == "mia" || d.name == "deepseek41");
    s.doors
        .iter_mut()
        .find(|d| d.name == "deepseek41")
        .unwrap()
        .taken = Some(3);
    let p = placed(decide(&s, &req(json!({"window": "480k"}))));
    assert_eq!(p.door, "mia", "more free seats");
    let mia = s.doors.iter_mut().find(|d| d.name == "mia").unwrap();
    mia.fail_rate = Some(0.0);
    mia.fail_by_need.insert("window".into(), 0.8);
    let p = placed(decide(&s, &req(json!({"window": "480k"}))));
    assert_eq!(p.door, "deepseek41", "mia fails window starts");
    let mut only_mia = s.clone();
    only_mia.doors.retain(|d| d.name == "mia");
    match decide(&only_mia, &req(json!({"window": "480k"}))) {
        Decision::Wait { why, .. } => assert!(why.contains("mia fails 80%"), "{why}"),
        other => panic!("expected the budget rule to drop mia, got {other:?}"),
    }
    let p = placed(decide(&only_mia, &req(json!({"vision": false}))));
    assert_eq!(p.door, "mia", "a plain start reads the door-wide rate");
}

#[test]
fn a_pick_from_the_list_re_places_and_keeps_the_ladders_own() {
    let (s, r, p) = close_call();
    let other = Candidate {
        door: "darwin-spark2".into(),
        host: None,
    };
    let q = pick(&s, &r, &p, &other, DecidedBy::Qwen4).expect("on the list");
    assert_eq!(q.door, "darwin-spark2");
    assert_eq!(q.decided_by, DecidedBy::Qwen4);
    assert_eq!(
        q.ladder_pick,
        Some(Candidate {
            door: "darwin-spark1".into(),
            host: None
        })
    );
    assert_eq!(q.candidates, p.candidates);
    let same = pick(&s, &r, &p, &p.candidates[0], DecidedBy::Qwen4).unwrap();
    assert_eq!(
        same.ladder_pick, None,
        "an agreeing pick keeps no ladder pick"
    );
    let off = Candidate {
        door: "mia".into(),
        host: None,
    };
    assert_eq!(pick(&s, &r, &p, &off, DecidedBy::Qwen4), None);
    let off_host = Candidate {
        door: "darwin-spark2".into(),
        host: Some("lab1x1".into()),
    };
    assert_eq!(pick(&s, &r, &p, &off_host, DecidedBy::Qwen4), None);
}

#[test]
fn a_repick_swaps_an_unbound_hold_only() {
    let (s, r, p) = close_call();
    let mut q = Queue::new();
    let id = placed_hold(q.offer(&s, r.clone(), 0).0);
    let other = pick(&s, &r, &p, &p.candidates[1], DecidedBy::Qwen4).unwrap();
    assert!(q.repick(&id, other.clone()));
    assert_eq!(q.fold(s.clone()).held[&other.pool].len(), 1);
    q.bind(&id, "s-1");
    assert!(
        !q.repick(&id, p),
        "a running session is moved by placement.move"
    );
}

#[test]
fn binding_a_moved_session_releases_its_old_seat() {
    let s = one_door(4);
    let mut q = Queue::new();
    let a = placed_hold(q.offer(&s, by("r", json!({})), 0).0);
    q.bind(&a, "s-1");
    let mut moving = by("r", json!({}));
    moving.moving = Some("s-1".into());
    let b = placed_hold(q.offer(&s, moving, 1).0);
    let pool = s.doors[0].pool.clone();
    assert_eq!(q.fold(s.clone()).held[&pool].len(), 2);
    assert!(q.bind(&b, "s-1"));
    assert_eq!(q.bound_to("s-1").unwrap().id, b);
    assert_eq!(
        q.ended(&a),
        Some(format!("its session moved to {b}").as_str())
    );
    assert_eq!(q.fold(s).held[&pool].len(), 1);
}

#[test]
fn a_move_does_not_count_its_own_seat() {
    let s = one_door(1);
    let mut q = Queue::new();
    let a = placed_hold(q.offer(&s, by("r", json!({})), 0).0);
    q.bind(&a, "s-1");
    assert!(matches!(
        q.offer(&s, by("r", json!({})), 1).0,
        Offer::Queued { .. }
    ));
    let mut moving = by("r", json!({}));
    moving.moving = Some("s-1".into());
    assert!(matches!(q.offer(&s, moving, 2).0, Offer::Placed { .. }));
}
