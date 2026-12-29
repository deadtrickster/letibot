use std::path::PathBuf;

use super::*;

fn tmp(name: &str) -> PathBuf {
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let d = std::env::temp_dir().join(format!(
        "letibot-taps-{name}-{}-{}",
        std::process::id(),
        N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// `/sys/class/net` as this host leaves it: one directory per interface.
fn fake_net(net_dir: &Path, names: &[&str]) {
    for n in names {
        std::fs::create_dir_all(net_dir.join(n)).unwrap();
    }
}

/// A tap with carrier - a guest is on it, which is firecode's own measure of a taken slot.
fn with_carrier(net_dir: &Path, name: &str) {
    std::fs::write(net_dir.join(name).join("carrier"), "1\n").unwrap();
}

/// A process in a fake `/proc`, and the run it is the firecracker of.
fn fake_proc(proc_root: &Path, pid: u32, run: &str) {
    let d = proc_root.join(pid.to_string());
    std::fs::create_dir_all(&d).unwrap();
    std::fs::write(d.join("cmdline"), format!("/firecracker\0--id\0{run}\0")).unwrap();
    std::fs::write(d.join("stat"), format!("{pid} (firecracker) S 1 1 1")).unwrap();
}

/// A run directory with the tap its jail was configured with.
fn fake_run(runs: &Path, run: &str, tap: &str) {
    let d = runs.join(run);
    let jail = runs.join(format!("{run}-jail"));
    std::fs::create_dir_all(&d).unwrap();
    std::fs::create_dir_all(&jail).unwrap();
    std::fs::write(d.join("project"), "/p/work\n").unwrap();
    std::fs::write(d.join("jail"), jail.display().to_string()).unwrap();
    std::fs::write(
        jail.join("vm-config.json"),
        format!(r#"{{"network-interfaces":[{{"iface_id":"eth0","host_dev_name":"{tap}"}}]}}"#),
    )
    .unwrap();
}

/// The taps a host has are the `fccode*` interfaces and nothing else; a directory that cannot be
/// read is no facts at all, which is not the same as a host with no taps.
#[test]
fn the_taps_a_host_has_are_the_fccode_interfaces() {
    let root = tmp("net");
    fake_net(
        &root,
        &["eth0", "lo", "fccode1", "fccode2", "fccode14", "docker0"],
    );
    // Typed as the function's own `Vec<String>`: `Option<Vec<_>>` has no cross-type comparison,
    // so a literal of `&str` is a type error rather than the same list.
    let want: Vec<String> = vec!["fccode1".into(), "fccode14".into(), "fccode2".into()];
    assert_eq!(
        taps(&root),
        Some(want),
        "`fccode*` only, in name order (`14` sorts between `1` and `2`)"
    );
    assert_eq!(taps(&root.join("gone")), None);
}

/// A tap is free when no live firecracker holds it. The holder is read off firecode's own
/// records, so a run directory whose VM is gone holds nothing.
#[test]
fn a_free_tap_is_one_no_live_vm_holds() {
    let root = tmp("free");
    let (net, runs, proc_root) = (root.join("net"), root.join("runs"), root.join("proc"));
    fake_net(&net, &["fccode1", "fccode2", "fccode3"]);
    fake_run(&runs, "firecode-20261014-191759-812644", "fccode2");
    fake_run(&runs, "firecode-20261013-010101-1", "fccode3");
    fake_proc(&proc_root, 861706, "firecode-20261014-191759-812644");

    let c = capacity(&net, &runs, &proc_root).unwrap();
    assert_eq!(c.taps, vec!["fccode1", "fccode2", "fccode3"]);
    assert_eq!(c.held, vec!["fccode2"]);
    assert_eq!(c.stale(), Vec::<String>::new());
    assert_eq!(c.free(), 2);
    assert!(!c.full());
    assert_eq!(c.busy_line(), "1 of 3 firecode taps are busy");
    assert_eq!(c.free_names(), vec!["fccode1", "fccode3"]);
}

/// With every tap held, the shortage is said with who holds them: the count, and one line per
/// VM. This is the sentence a start refuses with instead of booting for two minutes.
#[test]
fn a_box_with_every_tap_held_is_full_and_names_its_holders() {
    let root = tmp("full");
    let (net, runs, proc_root) = (root.join("net"), root.join("runs"), root.join("proc"));
    fake_net(&net, &["fccode1", "fccode2"]);
    fake_run(&runs, "firecode-20261014-191759-812644", "fccode1");
    fake_run(&runs, "firecode-20261015-101010-2", "fccode2");
    fake_proc(&proc_root, 1, "firecode-20261014-191759-812644");
    fake_proc(&proc_root, 2, "firecode-20261015-101010-2");

    let c = capacity(&net, &runs, &proc_root).unwrap();
    assert_eq!(c.free(), 0);
    assert!(c.full());
    assert_eq!(c.busy_line(), "2 of 2 firecode taps are busy; none is free");
    assert_eq!(c.free_names(), Vec::<String>::new());
    assert_eq!(c.holders(), vec![
        "fccode1: firecracker pid 1, run firecode-20261014-191759-812644 started 2026-10-14 19:17:59".to_string(),
        "fccode2: firecracker pid 2, run firecode-20261015-101010-2 started 2026-10-15 10:10:10".to_string(),
    ]);
}

/// A VM that died without giving its tap back is the case a start most needs to see: no
/// firecracker is running, yet the tap keeps carrier and `firecode up` will refuse it. Carrier is
/// what firecode counts, so it counts here too.
#[test]
fn a_tap_with_carrier_and_no_live_vm_is_still_busy() {
    let root = tmp("carrier");
    let (net, runs, proc_root) = (root.join("net"), root.join("runs"), root.join("proc"));
    fake_net(&net, &["fccode1", "fccode2"]);
    std::fs::create_dir_all(&runs).unwrap();
    std::fs::create_dir_all(&proc_root).unwrap();
    with_carrier(&net, "fccode1");

    let c = capacity(&net, &runs, &proc_root).unwrap();
    assert_eq!(c.live, 0);
    assert_eq!(c.carrier, vec!["fccode1"]);
    // No live VM claims it, so a refusal says so rather than pointing at nobody.
    assert_eq!(c.stale(), vec!["fccode1"]);
    assert_eq!(c.busy(), 1);
    assert_eq!(c.free(), 1);
    assert_eq!(c.free_names(), vec!["fccode2"]);
    assert!(!c.full());

    // The second one goes the same way and the box is out, with no VM running anywhere.
    with_carrier(&net, "fccode2");
    let c = capacity(&net, &runs, &proc_root).unwrap();
    assert!(c.full());
    assert_eq!(c.busy_line(), "2 of 2 firecode taps are busy; none is free");
    assert_eq!(c.holders(), Vec::<String>::new());
}

/// A host on which no tap was ever made is not a shortage: nothing frees by waiting, and the
/// refusal a person has to see there is firecode's own ("no taps, gone after a reboot").
#[test]
fn a_host_with_no_taps_at_all_is_not_a_shortage() {
    let root = tmp("none");
    let (net, runs, proc_root) = (root.join("net"), root.join("runs"), root.join("proc"));
    std::fs::create_dir_all(&runs).unwrap();
    std::fs::create_dir_all(&proc_root).unwrap();
    fake_net(&net, &["eth0"]);
    let c = capacity(&net, &runs, &proc_root).unwrap();
    assert_eq!(c.taps, Vec::<String>::new());
    assert_eq!(c.free(), 0);
    assert!(!c.full());
}

/// Half the facts is no facts: with firecode's `runs/` missing, the held half cannot be read,
/// and a start must not be refused on a guess.
#[test]
fn an_unreadable_runs_dir_is_no_facts_rather_than_a_refusal() {
    let root = tmp("partial");
    let net = root.join("net");
    fake_net(&net, &["fccode1"]);
    assert_eq!(
        capacity(&net, &root.join("no-runs"), &root.join("proc")),
        None
    );
    assert_eq!(
        capacity(&root.join("no-net"), &root.join("runs"), &root.join("proc")),
        None
    );
}

/// A run whose jail has no recorded tap holds a slot without naming it: the count still says
/// the box is out, and the VM shows up as holding no tap.
#[test]
fn a_vm_with_no_tap_recorded_still_occupies_the_box() {
    let root = tmp("untapped");
    let (net, runs, proc_root) = (root.join("net"), root.join("runs"), root.join("proc"));
    fake_net(&net, &["fccode1"]);
    let d = runs.join("firecode-20261014-191759-812644");
    std::fs::create_dir_all(&d).unwrap();
    std::fs::write(d.join("project"), "/p/work\n").unwrap();
    fake_proc(&proc_root, 7, "firecode-20261014-191759-812644");

    let c = capacity(&net, &runs, &proc_root).unwrap();
    assert_eq!(c.held, Vec::<String>::new());
    assert_eq!(c.live, 1);
    // The one tap is not named by any jail, yet the box has a VM on it: the count is what a
    // start reads, so a VM counts against the taps even when its jail is unreadable.
    assert_eq!(c.free(), 0);
    assert!(c.full());
}
