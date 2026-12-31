use super::*;

/// One argv, joined, for a view: the fixture every test below reads its mounts off.
fn argv_of(view: &ViewSpec, cwd: &Path) -> Vec<String> {
    build_argv(
        Path::new("/usr/bin/bwrap"),
        view,
        &Egress::Denied,
        &ConfinePlan { cwd, env: &[] },
    )
}

/// Every mount in an argv, as `(flag, source, destination)`. `--tmpfs` and friends take one path;
/// only the three binds carry two, and those are the ones a writability question is about.
fn binds(argv: &[String]) -> Vec<(String, PathBuf, PathBuf)> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < argv.len() {
        if matches!(
            argv[i].as_str(),
            "--bind" | "--ro-bind" | "--dev-bind" | "--bind-try" | "--ro-bind-try"
        ) && i + 2 < argv.len()
        {
            out.push((
                argv[i].clone(),
                PathBuf::from(&argv[i + 1]),
                PathBuf::from(&argv[i + 2]),
            ));
            i += 3;
        } else {
            i += 1;
        }
    }
    out
}

/// The LAST bind of each destination: what a command actually sees, since bwrap mounts in order
/// and a later mount over the same destination wins.
fn last_bind_at(argv: &[String]) -> Vec<(String, PathBuf, PathBuf)> {
    let all = binds(argv);
    all.iter()
        .enumerate()
        .filter(|(i, (_, _, dest))| !all[i + 1..].iter().any(|(_, _, later)| later == dest))
        .map(|(_, b)| b.clone())
        .collect()
}

/// The assertion the whole change is about: after the argv has been applied, no path this view
/// holds read-write is bound read-only. Read off [`last_bind_at`], because that is what a command
/// inside sees - a `--bind` followed by an `--ro-bind-try` of the same tree IS an `EROFS`.
fn assert_no_writable_is_read_only(view: &ViewSpec, argv: &[String]) {
    let last = last_bind_at(argv);
    for root in view.writable_roots() {
        let Some((flag, src, _)) = last.iter().find(|(_, _, d)| *d == root) else {
            continue;
        };
        assert!(
            !flag.starts_with("--ro-bind") && !flag.starts_with("--dev-bind"),
            "{} is bound read-write and `{flag} {src:?}` has the last word over it: {}",
            root.display(),
            argv.join(" ")
        );
    }
}

fn boundary_with(states: Vec<(Namespace, NsState)>) -> Boundary {
    let mut ns = BTreeMap::new();
    for n in Namespace::ALL {
        ns.insert(
            n,
            NsState::Entered {
                inode: format!("{n}:[1000{}]", n as u8),
            },
        );
    }
    for (n, s) in states {
        ns.insert(n, s);
    }
    let mut seals = BTreeMap::new();
    for k in SealKind::ALL {
        seals.insert(
            k,
            Seal::Held {
                how: format!("{k} was tested from inside the fixture"),
            },
        );
    }
    Boundary {
        mechanism: "bubblewrap 0.0.0 (fixture)".into(),
        platform: Mechanism::Namespaces,
        view: ViewSpec::project_only("/proj"),
        egress: Egress::Denied,
        ns,
        seals,
        props: BTreeMap::new(),
        measured_at: SystemTime::now(),
    }
}

#[test]
fn a_partial_boundary_describes_itself_as_partial() {
    // The sentence is computed from the state, so changing one entry in the map must change
    // the disclosure, and a hard-coded `confined` cannot pass.
    let full = boundary_with(vec![]);
    assert!(full.complete());
    assert!(!full.partial());
    assert!(
        full.describe().starts_with("confined;"),
        "{}",
        full.describe()
    );

    let partial = boundary_with(vec![(
        Namespace::Ipc,
        NsState::NotEntered {
            why: "the inode inside is the harness's own".into(),
        },
    )]);
    // Required namespaces are all there, so it still confines, and it must not describe
    // itself as if nothing were missing.
    assert!(partial.complete());
    assert!(partial.partial());
    let d = partial.describe();
    assert!(d.contains("PARTIALLY"), "{d}");
    assert!(d.contains("NOT ENTERED"), "{d}");
    assert!(d.contains("ipc"), "{d}");
    assert_eq!(partial.missing().len(), 1);
    assert_eq!(partial.missing()[0].0, Namespace::Ipc);
}

#[test]
fn a_boundary_missing_a_required_namespace_says_a_command_is_refused() {
    let broken = boundary_with(vec![(
        Namespace::Pid,
        NsState::NotEntered {
            why: "`--unshare-pid` did not take effect".into(),
        },
    )]);
    assert!(!broken.complete());
    let d = broken.describe();
    assert!(d.contains("NOT CONFINED"), "{d}");
    assert!(d.contains("refused"), "{d}");
    // The missing namespace is named with what it would have bought, so the reader knows
    // what they do not have.
    assert!(d.contains("cannot see or signal the daemon"), "{d}");
}

#[test]
fn a_shared_namespace_is_a_decision_and_not_a_failure() {
    // The two look identical from inside (the same inode as the harness) and are
    // different facts: collapsing them would report a declared egress as a broken
    // boundary, and the reverse.
    let b = Boundary {
        egress: Egress::Host {
            why: "the operator authorised `git push` to origin".into(),
        },
        ..boundary_with(vec![(
            Namespace::Net,
            NsState::SharedByDecision {
                why: "the operator authorised `git push` to origin".into(),
            },
        )])
    };
    assert!(b.complete(), "net is not required");
    assert!(!b.partial(), "a decision is not a missing namespace");
    let d = b.describe();
    assert!(d.contains("SHARED WITH THE HOST by decision"), "{d}");
    assert!(d.contains("git push"), "{d}");
    assert!(!d.contains("NOT ENTERED"), "{d}");
}

#[test]
fn the_default_disclosure_states_the_tmpfs_home_cost() {
    // A surprise slowdown nobody can explain is a worse disclosure than a sentence here.
    let d = boundary_with(vec![]).describe();
    assert!(d.contains("FRESH TMPFS"), "{d}");
    assert!(d.contains("build cache"), "{d}");
    assert!(d.contains("DENIED"), "{d}");
}

/// Red first: a wide seat hands the command the address of the user's own systemd
/// manager. The view already reaches `/run/user/<uid>/bus` unmasked; `--clearenv` was the
/// only thing hiding it, and `systemd-run --user` says "not defined" without the pair.
#[test]
fn a_wide_view_hands_the_command_the_user_bus_address() {
    let view = ViewSpec::project_only("/proj").wide();
    let a = build_argv(
        Path::new("/usr/bin/bwrap"),
        &view,
        &Egress::Host {
            why: "fixture".into(),
        },
        &ConfinePlan {
            cwd: Path::new("/proj"),
            env: &[],
        },
    );
    let joined = a.join(" ");
    // Computed from the uid, not inherited: whatever this process's `XDG_RUNTIME_DIR` is
    // (the gate's is a scratch directory), the manager lives at `/run/user/<uid>`.
    let uid = unsafe { libc::getuid() };
    let rd = format!("/run/user/{uid}");
    assert_eq!(
        super::user_bus_env()[0].1,
        rd,
        "the pair names the standard path"
    );
    assert!(joined.contains("--setenv XDG_RUNTIME_DIR "), "{joined}");
    assert!(
        joined.contains(&format!("--setenv XDG_RUNTIME_DIR {rd} "))
            || joined.ends_with(&format!("--setenv XDG_RUNTIME_DIR {rd}")),
        "the runtime dir is set to the standard path: {joined}"
    );
    assert!(
        joined.contains(&format!(
            "--setenv DBUS_SESSION_BUS_ADDRESS unix:path={rd}/bus"
        )),
        "the bus address is set beside it: {joined}"
    );
}

/// The tight view gets neither name: its `/run` is a fresh tmpfs with no socket in it, and
/// a pointer to a bus the view does not hold reads as a broken manager, not an absent one.
#[test]
fn a_tight_view_hands_out_no_user_bus_pointer() {
    let view = ViewSpec::project_only("/proj");
    let a = build_argv(
        Path::new("/usr/bin/bwrap"),
        &view,
        &Egress::Denied,
        &ConfinePlan {
            cwd: Path::new("/proj"),
            env: &[],
        },
    );
    let joined = a.join(" ");
    assert!(!joined.contains("XDG_RUNTIME_DIR"), "{joined}");
    assert!(!joined.contains("DBUS_SESSION_BUS_ADDRESS"), "{joined}");
}

/// The caller's own pair still wins: the wide pair rides BEFORE the caller's list, and
/// bwrap's last `--setenv` is the one the command starts with.
#[test]
fn the_calls_own_runtime_dir_beats_the_wide_views_pair() {
    let view = ViewSpec::project_only("/proj").wide();
    let a = build_argv(
        Path::new("/usr/bin/bwrap"),
        &view,
        &Egress::Host {
            why: "fixture".into(),
        },
        &ConfinePlan {
            cwd: Path::new("/proj"),
            env: &[("XDG_RUNTIME_DIR".to_string(), "/somewhere/else".to_string())],
        },
    );
    let at: Vec<usize> = a
        .iter()
        .enumerate()
        .filter(|(_, x)| *x == "XDG_RUNTIME_DIR")
        .map(|(i, _)| i)
        .collect();
    assert_eq!(
        at.len(),
        2,
        "the wide pair and the caller's: {}",
        a.join(" ")
    );
    assert_eq!(a[at[0] + 1], super::user_bus_env()[0].1);
    assert_eq!(a[at[1] + 1], "/somewhere/else", "the caller's comes last");
}

/// The disclosure says it, because a model decides `systemd-run --user` from the boundary
/// report and not from trying and failing.
#[test]
fn the_disclosure_says_whether_the_user_bus_is_reachable() {
    let bus = super::user_bus_env();
    let mut wide = boundary_with(vec![]);
    wide.view = ViewSpec::project_only("/proj").wide();
    let d = wide.describe();
    assert!(d.contains("user systemd bus: reachable"), "{d}");
    assert!(d.contains(&bus[1].1), "the address is named: {d}");
    let d = boundary_with(vec![]).describe();
    assert!(d.contains("user systemd bus: not offered"), "{d}");
}

#[test]
fn no_confinement_refuses_and_names_what_is_missing() {
    let c = NoConfinement::new("`bwrap` is not on `PATH`");
    let e = c
        .wrap(&ConfinePlan {
            cwd: Path::new("/proj"),
            env: &[],
        })
        .unwrap_err();
    let m = format!("{e}");
    assert!(m.contains("bwrap"), "{m}");
    assert!(m.contains("was NOT run"), "{m}");
    assert!(c.boundary().is_none());
    assert!(c.describe().contains("refuses to exec"));
}

/// A protected path that is not there is a name a command can claim, and bwrap can only mount
/// over what exists: each kind gets an empty read-only placeholder of its own kind, and a path
/// whose parent is absent gets none, because bwrap would make the parents in the real tree.
#[test]
fn a_protected_path_that_is_not_there_is_still_bound_read_only() {
    let dir = std::env::temp_dir().join(format!("letibot-protect-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("common/present")).expect("a fixture tree");
    let view = ViewSpec::project_only(&dir)
        .protecting(Protection::dir(dir.join("common/present")))
        .protecting(Protection::dir(dir.join("common/hooks")))
        .protecting(Protection::file(dir.join("common/packed-refs")))
        .protecting(Protection::dir(dir.join("common/gone/child")));
    let argv = build_argv_with(
        Path::new("/usr/bin/bwrap"),
        &view,
        &Egress::Denied,
        &ConfinePlan {
            cwd: &dir,
            env: &[],
        },
        Session::Detached,
    );
    let joined = argv.join(" ");
    let present = dir.join("common/present").display().to_string();
    assert!(
        joined.contains(&format!("--ro-bind {present} {present}")),
        "a path that is there is bound over itself: {joined}"
    );
    let hooks = dir.join("common/hooks").display().to_string();
    assert!(
        joined.contains(&format!("--tmpfs {hooks} --remount-ro {hooks}")),
        "an absent directory gets an empty one it cannot write: {joined}"
    );
    let packed = dir.join("common/packed-refs").display().to_string();
    assert!(
        joined.contains(&format!("--ro-bind /dev/null {packed}")),
        "an absent file is the empty read-only one every box has: {joined}"
    );
    assert!(
        !joined.contains(&dir.join("common/gone").display().to_string()),
        "a parent that is absent is not made in the operator's tree: {joined}"
    );
    std::fs::remove_dir_all(&dir).ok();
}

/// The wide seat's argv: the machine at its own paths and writable, with the stores masked out
/// of it. Nothing is bound twice, and the mask is the whole of what the view hides.
#[test]
fn a_wide_view_binds_the_machine_and_masks_the_stores_it_is_given() {
    let dir = std::env::temp_dir().join(format!("letibot-wide-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let home = dir.join("home");
    std::fs::create_dir_all(home.join(".ssh")).expect("a fake store");
    std::fs::write(home.join(".npmrc"), "//registry/:_authToken=fake\n").expect("a fake file");
    std::fs::create_dir_all(dir.join("project")).expect("a project");
    let tmp = dir.join("tmp");
    let view = ViewSpec::project_only(dir.join("project"))
        .with_home(HomeView::Dir(home.clone()))
        .with_tmp(TmpView::Session(tmp.clone()))
        .wide()
        .masking([home.join(".ssh"), home.join(".npmrc"), home.join(".aws")]);
    let argv = build_argv_with(
        Path::new("/usr/bin/bwrap"),
        &view,
        &Egress::Denied,
        &ConfinePlan {
            cwd: &dir,
            env: &[],
        },
        Session::Detached,
    );
    let joined = argv.join(" ");
    assert!(joined.contains("--dev-bind / /"), "{joined}");
    // Still this command's own `/proc`, because the PID namespace above it is.
    assert!(joined.contains("--proc /proc"), "{joined}");
    let ssh = home.join(".ssh").display().to_string();
    assert!(
        joined.contains(&format!("--tmpfs {ssh} --remount-ro {ssh}")),
        "a store that is a directory is an empty one: {joined}"
    );
    let npmrc = home.join(".npmrc").display().to_string();
    assert!(
        joined.contains(&format!("--dev-bind /dev/null {npmrc}")),
        "a store that is a file is the unreadable empty one: {joined}"
    );
    assert!(
        !joined.contains(&home.join(".aws").display().to_string()),
        "a store that is not there has no mount point, and making one writes the operator's \
             home: {joined}"
    );
    // The machine IS the view, so nothing is bound a second time: no system roots, no project,
    // and the machine keeps its own `/tmp`.
    assert!(!joined.contains("--ro-bind-try"), "{joined}");
    assert!(!joined.contains("--tmpfs /tmp "), "{joined}");
    let project = dir.join("project").display().to_string();
    assert!(
        !joined.contains(&format!("--bind {project} {project}")),
        "{joined}"
    );
    assert!(
        joined.contains(&format!("--setenv HOME {}", home.display())),
        "{joined}"
    );
    assert!(
        joined.contains(&format!("--setenv TMPDIR {}", tmp.display())),
        "the session's scratch reaches a wide command as $TMPDIR: {joined}"
    );
    assert!(
        joined.contains("--unshare-net"),
        "a read-only seat has no network: {joined}"
    );
    // And the same view with the network seated does not take it away.
    let open = build_argv_with(
        Path::new("/usr/bin/bwrap"),
        &view,
        &Egress::Host {
            why: "a test".into(),
        },
        &ConfinePlan {
            cwd: &dir,
            env: &[],
        },
        Session::Detached,
    )
    .join(" ");
    assert!(!open.contains("--unshare-net"), "{open}");
    std::fs::remove_dir_all(&dir).ok();
}

/// A file inside a directory that is masked as an empty tmpfs is already hidden, and bwrap
/// cannot make a mount point in that read-only tmpfs: no mount is emitted for it.
#[test]
fn nothing_is_mounted_inside_a_directory_masked_as_empty() {
    let dir = std::env::temp_dir().join(format!("letibot-wide-in-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let home = dir.join("home");
    let store = home.join(".local/share/letibot");
    std::fs::create_dir_all(&store).expect("a fake store");
    let lease = store.join("room-x.lease");
    std::fs::write(&lease, "").expect("a fake lease");
    std::fs::create_dir_all(dir.join("project")).expect("a project");
    let view = ViewSpec::project_only(dir.join("project"))
        .with_home(HomeView::Dir(home.clone()))
        .wide()
        .masking([store.clone()])
        .hiding(lease.clone());
    let joined = build_argv_with(
        Path::new("/usr/bin/bwrap"),
        &view,
        &Egress::Denied,
        &ConfinePlan {
            cwd: &dir,
            env: &[],
        },
        Session::Detached,
    )
    .join(" ");
    let s = store.display().to_string();
    assert!(joined.contains(&format!("--tmpfs {s} ")), "{joined}");
    assert!(
        !joined.contains(&format!("/dev/null {}", lease.display())),
        "a mount under the emptied store fails every spawn: {joined}"
    );
    std::fs::remove_dir_all(&dir).ok();
}

/// The masked store keeps its data: bound read-only into the empty tmpfs before the remount,
/// with a token inside a data directory covered and a top-level secret not mounted at all.
#[test]
fn the_masked_store_mounts_its_data_read_only_and_covers_its_secrets() {
    let dir = std::env::temp_dir().join(format!("letibot-store-data-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let home = dir.join("home");
    let store = home.join(".local/share/letibot");
    std::fs::create_dir_all(store.join("logs")).expect("a fake store");
    std::fs::create_dir_all(dir.join("project")).expect("a project");
    for f in [
        "sessions.db",
        "room-x.token",
        "logs/a.jsonl",
        "logs/y.token",
    ] {
        std::fs::write(store.join(f), "").expect("a store file");
    }
    let view = ViewSpec::project_only(dir.join("project"))
        .with_home(HomeView::Dir(home.clone()))
        .wide()
        .masking([store.clone()]);
    let joined = build_argv_with(
        Path::new("/usr/bin/bwrap"),
        &view,
        &Egress::Denied,
        &ConfinePlan {
            cwd: &dir,
            env: &[],
        },
        Session::Detached,
    )
    .join(" ");
    let s = store.display().to_string();
    let db = format!("--ro-bind {s}/sessions.db {s}/sessions.db");
    let logs = format!("--ro-bind {s}/logs {s}/logs");
    let cover = format!("--ro-bind /dev/null {s}/logs/y.token");
    let remount = format!("--remount-ro {s}");
    let at = |needle: &str| {
        joined
            .find(needle)
            .unwrap_or_else(|| panic!("{needle}: {joined}"))
    };
    assert!(at(&format!("--tmpfs {s} ")) < at(&db), "{joined}");
    assert!(
        at(&db) < at(&remount) && at(&logs) < at(&remount),
        "{joined}"
    );
    assert!(
        at(&logs) < at(&cover) && at(&cover) < at(&remount),
        "{joined}"
    );
    assert!(!joined.contains("room-x.token"), "{joined}");
    std::fs::remove_dir_all(&dir).ok();
}

/// The masked config directory keeps the ssh pair readable — the host keys and the directory of
/// identity files the operator put there for this — and a file granted inside it, and nothing
/// else: the providers file stays under the empty tmpfs. This is what a session running `ssh`
/// needs. `ssh` opens the host keys before it authenticates and loads the identity file after,
/// with `Load key …` if that second read fails, so a view missing either half never reaches the
/// far machine.
#[test]
fn the_masked_config_dir_mounts_the_ssh_pair_and_a_granted_key_and_denies_the_rest() {
    let dir = std::env::temp_dir().join(format!("letibot-config-dir-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let home = dir.join("home");
    let config = home.join(".config/letibot");
    let key = config.join("keys/lab2x1");
    std::fs::create_dir_all(config.join("keys")).expect("a fake config dir");
    std::fs::create_dir_all(dir.join("project")).expect("a project");
    for f in [config.join("known_hosts"), key.clone()] {
        std::fs::write(&f, "").expect("a config file");
    }
    std::fs::write(config.join("providers.toml"), "").expect("the providers file");
    let argv = |view: &ViewSpec| {
        build_argv_with(
            Path::new("/usr/bin/bwrap"),
            view,
            &Egress::Denied,
            &ConfinePlan {
                cwd: &dir,
                env: &[],
            },
            Session::Detached,
        )
        .join(" ")
    };
    let granted = ViewSpec::project_only(dir.join("project"))
        .with_home(HomeView::Dir(home.clone()))
        .wide()
        .masking([config.clone()])
        .granting(Grant::ReadOnly {
            path: key.clone(),
            why: "granted on a card".into(),
        });
    let joined = argv(&granted);
    let c = config.display().to_string();
    let known = format!("--ro-bind-try {c}/known_hosts {c}/known_hosts");
    let keys = format!("--ro-bind-try {c}/keys {c}/keys");
    let identity = format!("--ro-bind-try {c}/keys/lab2x1 {c}/keys/lab2x1");
    let remount = format!("--remount-ro {c}");
    let at = |needle: &str| {
        joined
            .find(needle)
            .unwrap_or_else(|| panic!("{needle}: {joined}"))
    };
    assert!(at(&format!("--tmpfs {c} ")) < at(&known), "{joined}");
    assert!(at(&known) < at(&remount), "{joined}");
    assert!(at(&identity) < at(&remount), "{joined}");

    // No grant at all: the pair is still bound, because a session reaches a declared host without
    // a card now — and the providers file is not, which is the other half of the rule.
    let bare = ViewSpec::project_only(dir.join("project"))
        .with_home(HomeView::Dir(home))
        .wide()
        .masking([config]);
    let joined = argv(&bare);
    assert!(joined.contains(&known), "{joined}");
    assert!(joined.contains(&keys), "{joined}");
    assert!(!joined.contains("providers.toml"), "{joined}");
    std::fs::remove_dir_all(&dir).ok();
}

/// One list, two renderings: the Linux seat's masks are the paths the macOS profile denies,
/// over the same home, so a store added to one cannot be missing from the other.
#[test]
fn the_wide_seats_masks_are_the_list_the_macos_seat_denies() {
    use crate::exec::seat;
    let dir = std::env::temp_dir().join(format!("letibot-parity-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let home = dir.join("operator");
    let mut want: Vec<PathBuf> = crate::exec::seatbelt::deny_under_home(true)
        .into_iter()
        .map(|rel| home.join(rel))
        .collect();
    want.sort();
    want.dedup();
    // Every store made, so the argv carries one mount per entry and the comparison is about
    // the list rather than about what this box happens to have.
    for p in &want {
        std::fs::create_dir_all(p).expect("a fake store");
    }
    std::fs::create_dir_all(dir.join("project")).expect("a project");
    let wide = seat::seat_for_level(
        seat::Level::Wide,
        &crate::mode::Mode::WRITES_ALLOWED,
        "this machine",
        &[] as &[&str],
        &home,
        None,
    );
    assert_eq!(
        wide.masked, want,
        "the seat holds the list both renderings read"
    );
    assert!(
        !want.iter().any(|p| p.ends_with(".config/gh")),
        "a top-level seat keeps gh's config, which is what the token it injects is for: {want:?}"
    );
    let view = ViewSpec::project_only(dir.join("project"))
        .with_home(HomeView::Dir(home.clone()))
        .wide()
        .masking(wide.masked.iter().cloned());
    let argv = build_argv_with(
        Path::new("/usr/bin/bwrap"),
        &view,
        &Egress::Denied,
        &ConfinePlan {
            cwd: &dir,
            env: &[],
        },
        Session::Detached,
    );
    let joined = argv.join(" ");
    // Every entry is emptied and then remounted read-only, with the config directory's own hole
    // (`known_hosts`, `keys/`) bound into the tmpfs between the two — which is why the pair is
    // asked for by position rather than as adjacent words.
    let at = |needle: &str| {
        joined
            .find(needle)
            .unwrap_or_else(|| panic!("{needle} is missing: {joined}"))
    };
    for p in &want {
        let p = p.display().to_string();
        assert!(
            at(&format!("--tmpfs {p} ")) < at(&format!("--remount-ro {p}")),
            "{p} is on the macOS deny list and not masked here, or not remounted read-only \
             after what the mask leaves through: {joined}"
        );
    }
    std::fs::remove_dir_all(&dir).ok();
}

/// A runtime directory is covered once, and only what no cover holds needs a mask of its own: the
/// ssh master left in the temp directory's root, and a `$LETIBOT_SOCKET` outside the directories.
/// One socket in a directory is not a socket a view masks by name.
#[test]
fn a_runtime_directory_is_covered_and_only_the_temp_roots_socket_is_masked() {
    let dir = std::env::temp_dir().join(format!("letibot-dsock-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let run = dir.join("run/letibot");
    std::fs::create_dir_all(&run).unwrap();
    std::fs::write(run.join("abc.sock"), "").unwrap();
    std::fs::write(run.join("abc.json"), "").unwrap();
    std::fs::write(dir.join("letibot-ssh-1-x-call.sock"), "").unwrap();
    std::fs::write(dir.join("other.sock"), "").unwrap();
    let elsewhere = daemon_sockets_elsewhere_in(
        std::slice::from_ref(&run),
        &dir,
        Some(dir.join("named.sock")),
        None,
    );
    let has =
        |p: PathBuf| elsewhere.contains(&p) || elsewhere.contains(&p.canonicalize().unwrap_or(p));
    assert!(has(dir.join("letibot-ssh-1-x-call.sock")), "{elsewhere:?}");
    assert!(has(dir.join("named.sock")), "{elsewhere:?}");
    assert!(
        !elsewhere.iter().any(|p| p.starts_with(&run)),
        "a socket in a runtime directory is behind the cover, not a mask of its own: {elsewhere:?}"
    );
    assert!(
        !elsewhere.iter().any(|p| p.ends_with("other.sock")),
        "{elsewhere:?}"
    );
    let covers = daemon_socket_covers_in(std::slice::from_ref(&run), None);
    assert_eq!(covers.len(), 1, "one directory is one cover: {covers:?}");
    assert!(covers[0].kept.is_empty(), "a tight seat keeps no door");
    std::fs::remove_dir_all(&dir).ok();
}

/// The wide seat keeps the one socket it was given and covers the directory the rest of the
/// daemon's sockets are in: a command cannot lift its own mode on the socket the person's head is
/// attached to, and no bwrap argument names a socket that its owner could have removed.
#[test]
fn the_wide_seat_reaches_only_the_socket_it_was_given() {
    let dir = std::env::temp_dir().join(format!("letibot-dwide-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let run = dir.join("run/letibot");
    std::fs::create_dir_all(&run).unwrap();
    let given = run.join("abc-peer.sock");
    std::fs::write(run.join("abc.sock"), "").unwrap();
    std::fs::write(&given, "").unwrap();
    std::fs::write(run.join("ssh-x-1-call.sock"), "").unwrap();
    let covers = daemon_socket_covers_in(std::slice::from_ref(&run), Some(&given));
    assert_eq!(covers.len(), 1, "{covers:?}");
    assert_eq!(covers[0].kept, vec![given.clone()], "the door it was given");
    let denied = covered_sockets(&covers);
    let names: Vec<String> = denied
        .iter()
        .filter_map(|p| p.file_name())
        .map(|n| n.to_string_lossy().to_string())
        .collect();
    assert!(
        names.iter().any(|n| n == "abc.sock") && names.iter().any(|n| n == "ssh-x-1-call.sock"),
        "the heads' socket and the ssh master are held back in the wide seat too: {denied:?}"
    );
    assert!(
        !names.iter().any(|n| n == "abc-peer.sock"),
        "the socket the command was given stays reachable: {denied:?}"
    );
    std::fs::remove_dir_all(&dir).ok();
}

/// What bwrap is handed for a covered directory: one `--tmpfs`, the given socket bound back
/// read-write, and NOTHING mask-by-name inside it. A mask per socket is a start that fails when
/// the socket's owner removes it first, which is this bug.
#[test]
fn a_covered_directory_is_one_mount_and_names_no_socket_inside_it() {
    let dir = std::env::temp_dir().join(format!("letibot-cover-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let run = dir.join("run/letibot");
    std::fs::create_dir_all(&run).unwrap();
    std::fs::create_dir_all(dir.join("project")).unwrap();
    std::fs::create_dir_all(dir.join("home")).unwrap();
    let given = run.join("abc-peer.sock");
    for n in ["abc.sock", "oneshot-1-peer.sock", "abc.json"] {
        std::fs::write(run.join(n), "").unwrap();
    }
    std::fs::write(&given, "").unwrap();
    let view = ViewSpec::project_only(dir.join("project"))
        .with_home(HomeView::Dir(dir.join("home")))
        .wide()
        .covering(&run, vec![given.clone()]);
    let argv = build_argv_with(
        Path::new("/usr/bin/bwrap"),
        &view,
        &Egress::Denied,
        &ConfinePlan {
            cwd: &dir.join("project"),
            env: &[],
        },
        Session::Detached,
    );
    let joined = argv.join(" ");
    let cover = joined
        .find(&format!("--tmpfs {}", run.display()))
        .unwrap_or_else(|| panic!("the directory is one mount: {joined}"));
    let door = joined
        .find(&format!(
            "--bind-try {} {}",
            given.display(),
            given.display()
        ))
        .unwrap_or_else(|| panic!("the socket it was given is bound back: {joined}"));
    assert!(
        cover < door,
        "the door is bound after the directory is covered, or the mount erases it: {joined}"
    );
    for n in ["abc.sock", "oneshot-1-peer.sock", "abc.json"] {
        let p = run.join(n).display().to_string();
        assert!(
            !joined.contains(&format!("{p} ")),
            "{n} is named by a mask, and its owner can remove it before the mount: {joined}"
        );
    }
    assert!(
        !joined.contains(&format!("--ro-bind /dev/null {}", run.display())),
        "the directory is one mount, not a bind per entry: {joined}"
    );
    std::fs::remove_dir_all(&dir).ok();
}

/// The wide seat's persistence, history and git-config rules, read from the same lists by both
/// renderings: denied outright on the macOS profile and masked here, and the read-only files
/// written nowhere in either.
#[test]
fn the_wide_seats_persistence_and_history_rules_hold_in_both_renderings() {
    use crate::exec::{seat, seatbelt};
    let dir = std::env::temp_dir().join(format!("letibot-persist-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let home = dir.join("operator");
    std::fs::create_dir_all(home.join(".config/git")).expect("a fake home");
    std::fs::create_dir_all(dir.join("project")).expect("a project");
    std::fs::write(home.join(".gitconfig"), "[user]\n").unwrap();
    std::fs::write(home.join(".config/git/config"), "").unwrap();
    let denied = [
        "Library/LaunchAgents",
        ".zlogin",
        ".zprofile",
        ".bash_profile",
        ".profile",
        ".oh-my-zsh/custom",
        ".zsh_history",
        ".bash_history",
    ];
    let deny = seatbelt::deny_under_home(true);
    for d in denied {
        assert!(deny.contains(&d), "{d} is not on the seat's deny list");
    }
    let mut view = ViewSpec::project_only(dir.join("project"))
        .with_home(HomeView::Dir(home.clone()))
        .wide();
    let wide = seat::seat_for_level(
        seat::Level::Wide,
        &crate::mode::Mode::WRITES_ALLOWED,
        "this machine",
        &[] as &[&str],
        &home,
        None,
    );
    assert!(
        !deny.contains(&".config/gh") && !wide.masked.iter().any(|p| p.ends_with(".config/gh")),
        "gh stays readable in the top-level seat"
    );
    view = view.masking(wide.masked.iter().cloned());
    for p in seat::wide_protected(&home) {
        view = view.protecting(p);
    }
    let argv = build_argv_with(
        Path::new("/usr/bin/bwrap"),
        &view,
        &Egress::Denied,
        &ConfinePlan {
            cwd: &dir,
            env: &[],
        },
        Session::Detached,
    )
    .join(" ");
    for rel in crate::secrets::SEAT_READ_ONLY {
        let p = home.join(rel);
        if p.exists() {
            let p = p.display().to_string();
            assert!(argv.contains(&format!("--ro-bind {p} {p}")), "{p}: {argv}");
        }
    }
    let layout = seatbelt::Layout::of(&view, &home, &dir);
    let profile = seatbelt::render_profile(&view, &Egress::Denied, &layout);
    for rel in crate::secrets::SEAT_READ_ONLY {
        let p = home.join(rel);
        assert!(
            profile.contains(&format!("(subpath \"{}\")", p.display())),
            "{rel} is writable on macOS: {profile}"
        );
    }
    for d in denied {
        assert!(
            layout.deny.contains(&home.join(d)),
            "{d} is not denied on macOS"
        );
    }
    std::fs::remove_dir_all(&dir).ok();
}

/// A tight view reaches the operator's home only through a grant, and a grant of a toolchain
/// directory carries a credential store with it: the store is masked, the toolchain is not, and a
/// store the view does not reach gets no mount at all.
#[test]
fn a_grant_reaches_a_store_and_the_store_is_masked_and_the_toolchain_is_not() {
    use crate::exec::seat;
    let dir = std::env::temp_dir().join(format!("letibot-grantmask-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let home = dir.join("operator");
    let cargo = home.join(".cargo");
    std::fs::create_dir_all(&cargo).expect("a fake toolchain");
    std::fs::create_dir_all(home.join(".ssh")).expect("a fake store");
    std::fs::write(cargo.join("credentials.toml"), "token\n").expect("a fake store");
    std::fs::create_dir_all(dir.join("project")).expect("a project");
    let seat = seat::seat_view(
        &crate::mode::Mode::WRITES_ALLOWED,
        "this machine",
        &[cargo.display().to_string()],
        &home,
    );
    let view = seat.grants.iter().fold(
        ViewSpec::project_only(dir.join("project")).masking(seat.masked.iter().cloned()),
        |v, g| v.granting(g.clone()),
    );
    let argv = build_argv_with(
        Path::new("/usr/bin/bwrap"),
        &view,
        &Egress::Denied,
        &ConfinePlan {
            cwd: &dir,
            env: &[],
        },
        Session::Detached,
    );
    let joined = argv.join(" ");
    let granted = cargo.display().to_string();
    assert!(
        joined.contains(&format!("--ro-bind-try {granted} {granted}")),
        "the toolchain is bound read-only: {joined}"
    );
    let store = cargo.join("credentials.toml").display().to_string();
    assert!(
        joined.contains(&format!("--dev-bind /dev/null {store}")),
        "the store inside the grant is masked: {joined}"
    );
    assert!(
        !joined.contains(&cargo.join("config.toml").display().to_string()),
        "the toolchain's own config is not the fence's business: {joined}"
    );
    assert!(
        !joined.contains(&home.join(".ssh").display().to_string()),
        "a store the view does not reach gets no mount point: {joined}"
    );
    // And the disclosure says so, in the view's own summary and in the model's brief.
    assert!(
        view.summary().contains("masked inside the grants"),
        "{}",
        view.summary()
    );
    assert!(
        view.summary().contains(&store),
        "the disclosure names the path: {}",
        view.summary()
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn unconfined_says_so_rather_than_saying_nothing() {
    let c = Unconfined::because("HostBackend::executable asks for no boundary");
    assert!(
        c.wrap(&ConfinePlan {
            cwd: Path::new("/"),
            env: &[]
        })
        .unwrap()
        .is_empty()
    );
    let d = c.describe();
    assert!(d.contains("NOT CONFINED"), "{d}");
    assert!(d.contains("whole filesystem"), "{d}");
    // It claims no view, so nothing produces an absence note blaming a boundary that is
    // not there.
    assert!(!c.outside_view(Path::new("/home/dead/.ssh/id_rsa")));
    assert!(
        c.absence_notes("cat: /etc/shadow: No such file or directory")
            .is_empty()
    );
}

#[test]
fn the_view_is_lexical_and_the_parent_chain_is_inside_it() {
    let v = ViewSpec::project_only("/home/dead/Projects/letibot");
    assert!(!v.outside(Path::new("/home/dead/Projects/letibot/crates/tools")));
    assert!(v.outside(Path::new("/home/dead/.ssh/id_rsa")));
    assert!(v.outside(Path::new("/home/dead/Projects/other")));
    assert!(v.outside(Path::new("/root/.ssh/id_rsa")));
    assert!(v.outside(Path::new("/etc/shadow")));
    // `/usr` is a system root, so it is in the view and must not produce a note.
    assert!(!v.outside(Path::new("/usr/bin/cc")));
    // The parent chain to the project exists inside as empty directories, so a listing of
    // it succeeds and calling it absent would be a note about something the command sees.
    assert!(!v.outside(Path::new("/home/dead")));
    assert!(!v.outside(Path::new("/home")));
    // A relative path is not this function's question.
    assert!(!v.outside(Path::new("crates/tools")));
}

#[test]
fn a_granted_path_is_in_the_view_and_its_consequence_is_printed() {
    let v = ViewSpec::project_only("/proj").granting(Grant::ReadOnly {
        path: PathBuf::from("/home/dead/.cargo"),
        why: "the crate registry cache, so a build does not re-download".into(),
    });
    assert!(!v.outside(Path::new("/home/dead/.cargo/registry")));
    assert!(v.outside(Path::new("/home/dead/.ssh")));
    let s = v.summary();
    assert!(s.contains("READABLE INTO CONTEXT"), "{s}");
    assert!(s.contains("re-download"), "{s}");
}

#[test]
fn an_absent_path_is_reported_as_absent_from_the_view_and_not_as_missing() {
    // A bare `ENOENT` is read as "the file does not exist", an empty-haystack answer.
    let b = boundary_with(vec![]);
    let notes = b.absence_notes("cat: /home/dead/.ssh/id_rsa: No such file or directory");
    assert_eq!(notes.len(), 1, "{notes:?}");
    let n = &notes[0];
    assert!(n.contains("not in this session's filesystem view"), "{n}");
    assert!(n.contains("/home/dead/.ssh/id_rsa"), "{n}");
    assert!(n.contains("no other spelling of the path"), "{n}");
    // The note must not claim the path exists on the host: nothing was stat'ed, and the
    // sentence does not assert it either way.
    assert!(!n.contains("exists on"), "{n}");
}

/// A refusal names the key that would grant the path, and says plainly when none can.
#[test]
fn an_absence_note_names_the_boundary_key_or_says_none_grants_it() {
    let home = Path::new("/home/dead");
    let ask = key_hint_under(Path::new("/home/dead/datasets"), Some(home));
    assert!(
        ask.contains("[boundary] grants_ro") && ask.contains("grants_rw"),
        "{ask}"
    );
    let never = key_hint_under(Path::new("/home/dead/.ssh/id_rsa"), Some(home));
    assert!(
        never.contains("never granted") && !never.contains("grants_ro"),
        "{never}"
    );
    let b = boundary_with(vec![]);
    let notes = b.absence_notes("cat: /nowhere/data: No such file or directory");
    assert!(notes[0].contains("[boundary] grants_ro"), "{}", notes[0]);
}

#[test]
fn a_hidden_file_inside_the_view_is_replaced_by_dev_null_and_one_outside_is_left_alone() {
    let dir = std::env::temp_dir().join(format!("letibot-hidden-argv-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let sock = dir.join("room-x.sock");
    std::fs::write(&sock, "").unwrap();
    let outside = std::env::temp_dir().join(format!("elsewhere-room-{}.sock", std::process::id()));
    let _ = std::fs::write(&outside, "");
    let view = ViewSpec::project_only(&dir)
        .hiding(&sock)
        .hiding("/nope/room.sock");
    let a = build_argv(
        Path::new("/usr/bin/bwrap"),
        &view,
        &Egress::Denied,
        &ConfinePlan {
            cwd: &dir,
            env: &[],
        },
    )
    .join(" ");
    assert!(
        a.contains(&format!("--ro-bind /dev/null {}", sock.display())),
        "{a}"
    );
    assert!(
        !a.contains("/nope/room.sock"),
        "an absent path is not made to appear: {a}"
    );
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_file(&outside);
}

#[test]
fn the_failure_note_names_both_grants_that_would_let_the_path_through() {
    // The card offers a read-only and a read-write answer, so a note naming only the first
    // sends a model that needs to WRITE to ask for a grant that cannot let it through.
    let b = boundary_with(vec![]);
    let notes = b.absence_notes("cat: /home/dead/.cargo/bin/cargo: No such file or directory");
    assert_eq!(notes.len(), 1, "{notes:?}");
    let n = &notes[0];
    assert!(n.contains("`/home/dead/.cargo/bin/cargo`"), "{n}");
    assert!(
        n.contains("`ReadOnly`"),
        "the read-only grant is named: {n}"
    );
    assert!(
        n.contains("`ReadWrite`"),
        "the write spelling the card offers is named too: {n}"
    );
    assert!(n.contains("the transcript"), "{n}");
    assert!(n.contains("the operator's to decide"), "{n}");
}

#[test]
fn the_model_is_told_what_its_view_holds_before_anything_fails() {
    // The failure note alone would leave a hermetic view reading as a broken
    // toolchain. The brief is what the prompt carries at open: the paths, and what `~` is.
    let b = boundary_with(vec![]);
    let t = b.model_brief();
    assert!(t.contains("`/proj`"), "the project is named: {t}");
    assert!(t.contains("/usr"), "the system roots are named: {t}");
    assert!(
        t.contains(TMPFS_HOME),
        "the home inside the view is named: {t}"
    );
    assert!(
        t.contains("not this machine's"),
        "and it says the home is the view's own: {t}"
    );
    assert!(
        t.contains("absent"),
        "a path outside is absent, not forbidden: {t}"
    );
    assert!(
        t.contains("no network") && t.contains("no routes"),
        "egress is stated: {t}"
    );
    assert!(t.contains("`ReadOnly`") && t.contains("`ReadWrite`"), "{t}");
    assert!(t.contains("the operator's to decide"), "{t}");
    // Nothing is granted in a plain view, and a brief that listed one would be a claim.
    assert!(!t.contains("Bound in"), "{t}");

    // A path bound in on purpose is in the brief, with the consequence the grant carries.
    let granted = Boundary {
        view: ViewSpec::project_only("/proj").granting(Grant::ReadOnly {
            path: PathBuf::from("/home/dead/.cargo"),
            why: "the registry, so a build does not re-download".into(),
        }),
        ..boundary_with(vec![])
    };
    let t = granted.model_brief();
    assert!(t.contains("/home/dead/.cargo"), "{t}");
    assert!(t.contains("READABLE INTO CONTEXT"), "{t}");
}

/// The wide seat's `$HOME` is the operator's own, and the brief said letibot owned it: a model
/// reading that treats `~` as scratch and somebody else's files as its own to tidy.
#[test]
fn the_brief_says_when_the_home_is_the_operators_own() {
    let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
        return;
    };
    let wide = Boundary {
        view: ViewSpec::project_only("/proj").with_home(HomeView::Dir(home.clone())),
        ..boundary_with(vec![])
    };
    let t = wide.model_brief();
    assert!(
        t.contains("THIS MACHINE'S OWN HOME"),
        "the wide home must not read as this view's own: {t}"
    );
    assert!(!t.contains("a directory letibot owns"), "{t}");
    assert!(t.contains("writable"), "{t}");

    // And a home the daemon made for the session still says so.
    let narrow = Boundary {
        view: ViewSpec::project_only("/proj").with_home(HomeView::Dir(home.join("letibot-home"))),
        ..boundary_with(vec![])
    };
    let t = narrow.model_brief();
    assert!(t.contains("a directory letibot owns"), "{t}");
    assert!(!t.contains("THIS MACHINE'S OWN HOME"), "{t}");
}

#[test]
fn a_session_tmp_is_bound_at_tmp_and_nothing_replaces_it() {
    // The two-call scratch idiom: a file one call wrote was gone in the next, and nothing
    // announces it. This is the argv half, `--tmpfs /tmp` gone and `--bind <dir> /tmp` there.
    let dir = PathBuf::from("/var/lib/letibot/scratch-1/tmp/s-a");
    let a = build_argv(
        Path::new("/usr/bin/bwrap"),
        &ViewSpec::project_only("/proj").with_tmp(TmpView::Session(dir.clone())),
        &Egress::Denied,
        &ConfinePlan {
            cwd: Path::new("/proj"),
            env: &[],
        },
    );
    let joined = a.join(" ");
    assert!(!joined.contains("--tmpfs /tmp"), "{joined}");
    assert!(
        joined.contains(&format!("--bind {} /tmp", dir.display())),
        "the session's own directory, bound at /tmp: {joined}"
    );
    // `/var/tmp` and `/run` are still fresh filesystems: the one thing `/var/tmp` means on
    // a host is that it survives a reboot, and `/run` holds the agent socket and the home.
    assert!(joined.contains("--tmpfs /var/tmp"), "{joined}");
    assert!(joined.contains("--tmpfs /run"), "{joined}");

    // And the default view is unchanged: one fresh tmpfs at `/tmp`, bound to nothing.
    let d = build_argv(
        Path::new("/usr/bin/bwrap"),
        &ViewSpec::project_only("/proj"),
        &Egress::Denied,
        &ConfinePlan {
            cwd: Path::new("/proj"),
            env: &[],
        },
    )
    .join(" ");
    assert!(d.contains("--tmpfs /tmp"), "{d}");
}

#[test]
fn a_replaced_tmp_says_the_session_owns_it_and_not_that_it_starts_empty() {
    // The disclosure and the absence note both read off the view, so a `/tmp` that outlives
    // a command must not describe itself as one that does not.
    let dir = PathBuf::from("/var/lib/letibot/scratch-1/tmp/s-a");
    let v = ViewSpec::project_only("/proj").with_tmp(TmpView::Session(dir.clone()));
    let Presence::Replaced { what } = v.classify(Path::new("/tmp/host-file")) else {
        panic!("a session /tmp is still not the host's /tmp");
    };
    assert!(what.contains("this session's own"), "{what}");
    assert!(what.contains("survives between the calls"), "{what}");
    assert!(
        v.summary().contains(&dir.display().to_string()),
        "{}",
        v.summary()
    );
    assert!(
        v.summary().contains("there for the next"),
        "{}",
        v.summary()
    );
    // The note an `ENOENT` under it produces follows the same fact.
    let b = Bwrap {
        helper: PathBuf::from("/usr/bin/bwrap"),
        boundary: Boundary {
            view: v,
            ..boundary_with(vec![])
        },
    };
    let notes = b.absence_notes("cat: /tmp/gone.txt: No such file or directory");
    assert_eq!(notes.len(), 1, "{notes:?}");
    assert!(
        notes[0].contains("survives between the calls"),
        "{}",
        notes[0]
    );
    assert!(!notes[0].contains("starts empty"), "{}", notes[0]);
}

/// A `/run` grant is a socket at a path a program writes out of habit (`/var/run/docker.sock`), and
/// the view empties `/run` per command. The bind has to come after that tmpfs, and the two spellings
/// have to be one directory, or the socket is there for one of them and absent for the other.
#[test]
fn a_grant_under_run_binds_over_the_fresh_tmpfs_and_is_there_under_both_spellings() {
    let docker = |p: &str| crate::exec::confine::Grant::ReadWrite {
        path: PathBuf::from(p),
        why: "the operator's `[boundary] grants_rw`".to_string(),
    };
    let view = ViewSpec::project_only("/proj").granting(docker("/run/docker.sock"));
    let argv = build_argv(
        Path::new("/usr/bin/bwrap"),
        &view,
        &Egress::Denied,
        &ConfinePlan {
            cwd: Path::new("/proj"),
            env: &[],
        },
    );
    let at = |needle: &str| {
        argv.iter()
            .position(|a| a == needle)
            .unwrap_or_else(|| panic!("{needle} is not in {argv:?}"))
    };
    // The whole file is a fresh tmpfs under the view, and the grant is a mount over it: bwrap takes
    // the last mount at a path, so the other order would hide the socket inside the empty one.
    let tmpfs = at("/run");
    assert_eq!(argv[tmpfs - 1], "--tmpfs", "{argv:?}");
    let bound = argv
        .windows(3)
        .position(|w| w[0] == "--bind-try" && w[1] == "/run/docker.sock")
        .expect("the grant is bound");
    assert!(
        bound > tmpfs,
        "the grant must be bound after the tmpfs that empties `/run`: {argv:?}"
    );
    assert_eq!(argv[bound + 2], "/run/docker.sock");
    // One directory, two spellings, so a program that asks for `/var/run/docker.sock` finds it.
    let link = argv
        .windows(3)
        .position(|w| w[0] == "--symlink" && w[1] == "/run" && w[2] == "/var/run")
        .expect("`/var/run` is linked to `/run`");
    assert!(link > tmpfs && link < bound, "{argv:?}");
    assert_eq!(
        view.classify(Path::new("/var/run/docker.sock")),
        Presence::Inside,
        "the spelling a program uses is in the view too"
    );

    // The grant the other way round is the same directory: `/var/run/x` puts `/run/x` in the view.
    let other = ViewSpec::project_only("/proj").granting(docker("/var/run/docker.sock"));
    assert_eq!(
        other.classify(Path::new("/run/docker.sock")),
        Presence::Inside
    );
    // bwrap cannot make a mount point through the symlink, so that grant is mounted at `/run`.
    let plan = ConfinePlan {
        cwd: Path::new("/proj"),
        env: &[],
    };
    let mounted_at_run = |argv: &[String]| {
        argv.windows(3).any(|w| {
            w[0] == "--bind-try" && w[1] == "/var/run/docker.sock" && w[2] == "/run/docker.sock"
        })
    };
    let other_argv = build_argv(Path::new("/usr/bin/bwrap"), &other, &Egress::Denied, &plan);
    assert!(mounted_at_run(&other_argv), "{other_argv:?}");
    let wide = ViewSpec::project_only("/proj")
        .wide()
        .granting(docker("/var/run/docker.sock"));
    let wide_argv = build_argv(Path::new("/usr/bin/bwrap"), &wide, &Egress::Denied, &plan);
    assert!(mounted_at_run(&wide_argv), "{wide_argv:?}");
    // And with no such grant, neither spelling is: `/run` is a fresh tmpfs and `/var/run` is
    // nothing at all, so a claim of `Inside` here would be the view lying.
    let plain = ViewSpec::project_only("/proj");
    assert!(matches!(
        plain.classify(Path::new("/var/run/docker.sock")),
        Presence::Outside
    ));
    assert!(matches!(
        plain.classify(Path::new("/run/docker.sock")),
        Presence::Replaced { .. }
    ));
    let no_link = build_argv(
        Path::new("/usr/bin/bwrap"),
        &plain,
        &Egress::Denied,
        &ConfinePlan {
            cwd: Path::new("/proj"),
            env: &[],
        },
    );
    assert!(
        !no_link.iter().any(|a| a == "--symlink"),
        "a view that grants nothing under `/run` is the argv it always was: {no_link:?}"
    );
}

#[test]
fn a_replaced_root_is_its_own_answer_and_not_either_of_the_other_two() {
    // The middle answer, and the note that would have been wrong: `/tmp` exists inside, so
    // calling it outside claims it cannot be reached; it is a fresh tmpfs, so calling it
    // inside leaves a bare `ENOENT` about a host file that really is invisible.
    let v = ViewSpec::project_only("/proj");
    assert_eq!(v.classify(Path::new("/proj/src")), Presence::Inside);
    assert_eq!(v.classify(Path::new("/opt/thing")), Presence::Outside);
    assert!(matches!(
        v.classify(Path::new("/tmp/host-file")),
        Presence::Replaced { .. }
    ));
    assert!(matches!(
        v.classify(Path::new("/proc/1234/cmdline")),
        Presence::Replaced { .. }
    ));
    // A project under `/tmp` is Inside, not Replaced: the bound roots are checked first,
    // and getting that order wrong would tell every fixture its workspace was a tmpfs.
    let under_tmp = ViewSpec::project_only("/tmp/letibot-fixture");
    assert_eq!(
        under_tmp.classify(Path::new("/tmp/letibot-fixture/src")),
        Presence::Inside
    );

    let b = boundary_with(vec![]);
    let notes = b.absence_notes("cat: /tmp/host-file: No such file or directory");
    assert_eq!(notes.len(), 1, "{notes:?}");
    assert!(notes[0].contains("fresh tmpfs"), "{}", notes[0]);
    assert!(notes[0].contains("starts empty"), "{}", notes[0]);
    // And it must NOT say the path is outside the view, because it is not.
    assert!(
        !notes[0].contains("not in this session's filesystem view"),
        "{}",
        notes[0]
    );
}

#[test]
fn a_miss_inside_the_view_gets_no_boundary_note() {
    // The false positive that would matter: a genuinely missing project file blamed on the
    // boundary sends the model looking for a grant it does not need.
    let b = boundary_with(vec![]);
    assert!(
        b.absence_notes("cat: /proj/src/nope.rs: No such file or directory")
            .is_empty()
    );
    assert!(b.absence_notes("hello, nothing is missing here").is_empty());
    // And a relative path, which is what most tools print.
    assert!(
        b.absence_notes("cat: src/nope.rs: No such file or directory")
            .is_empty()
    );
}

#[test]
fn the_absence_note_is_bounded_like_a_success_body() {
    // A miss must not produce an unbounded reply: see [`MAX_ABSENCE_PATHS`].
    let b = boundary_with(vec![]);
    let mut text = String::new();
    for i in 0..50 {
        text.push_str(&format!("cat: /opt/secret{i}: No such file or directory\n"));
    }
    let notes = b.absence_notes(&text);
    assert_eq!(notes.len(), 1);
    // Each path is named in the list and once more by its own grant sentence.
    let named: std::collections::BTreeSet<&str> = notes[0]
        .split('`')
        .filter(|t| t.starts_with("/opt/secret"))
        .collect();
    assert!(named.len() <= MAX_ABSENCE_PATHS, "named {}", named.len());
    assert!(
        notes[0].matches("/opt/secret").count() <= 2 * MAX_ABSENCE_PATHS,
        "{}",
        notes[0]
    );
}

/// A boundary over a real project directory, so the view's roots are paths a `stat` agrees
/// with rather than `/proj`. Its SYSTEM roots are empty on purpose: nothing of this box's own
/// is in the view, so a program that really exists here really is outside it.
fn a_boundary_over(project: &Path) -> Boundary {
    Boundary {
        view: ViewSpec {
            system: Vec::new(),
            ..ViewSpec::project_only(project)
        },
        ..boundary_with(vec![])
    }
}

/// A real directory this view does not contain, proved rather than hoped for: the note is about
/// a path that exists outside, and a fixture that cannot find one must fail here rather than
/// assert nothing and be counted as a pass.
fn a_dir_outside(view: &ViewSpec) -> PathBuf {
    let found = ["sh", "ls", "cat"]
        .into_iter()
        .filter_map(on_path)
        .filter_map(|p| p.parent().map(Path::to_path_buf))
        .find(|d| view.outside(d));
    match found {
        Some(d) => d,
        None => panic!(
            "no directory on this PATH is outside the fixture's view, so the case cannot be \
                 built here: PATH is {:?}",
            std::env::var_os("PATH")
        ),
    }
}

/// A program this box really has and the fixture's view really does not contain, with the word a
/// shell prints for it. Proved for [`a_dir_outside`]'s reason.
fn a_program_outside(view: &ViewSpec) -> (String, PathBuf) {
    let found = ["cargo", "sh", "ls"]
        .into_iter()
        .find_map(|n| on_path(n).map(|p| (n.to_string(), p)))
        .filter(|(_, p)| view.outside(p));
    match found {
        Some(pair) => pair,
        None => panic!(
            "no program on this PATH is outside the fixture's view, so the case cannot be \
                 built here: PATH is {:?}",
            std::env::var_os("PATH")
        ),
    }
}

/// A launch under a boundary binds the program it is about to exec when the view holds nothing at
/// its path: a stdio server installed outside the project (a build tree, `/opt`) is otherwise
/// `ENOENT` inside, which reads as "no such file" about a file that is right there on the host.
#[test]
fn a_launch_binds_the_program_the_view_does_not_hold() {
    let project = std::env::temp_dir().join(format!("confine-program-{}", std::process::id()));
    std::fs::create_dir_all(&project).expect("a project directory");
    let view = ViewSpec {
        system: Vec::new(),
        ..ViewSpec::project_only(&project)
    };
    let boundary = Boundary {
        view: view.clone(),
        ..boundary_with(vec![])
    };
    let b = Bwrap {
        helper: PathBuf::from("/usr/bin/bwrap"),
        boundary,
    };
    let plan = ConfinePlan {
        cwd: &project,
        env: &[],
    };
    let (_, program) = a_program_outside(&view);

    let argv = b.wrap_program(&plan, Some(&program)).expect("an argv");
    let at = argv
        .iter()
        .position(|a| a == &program.display().to_string())
        .unwrap_or_else(|| panic!("the program is not in the argv: {argv:?}"));
    assert_eq!(
        argv[at - 1],
        "--ro-bind-try",
        "the program is bound read-only: {argv:?}"
    );

    // And the wrap every OTHER command goes through binds nothing: a job's argv is not a program
    // the boundary starts, so it must not grow a mount of its own.
    let plain = b.wrap(&plan).expect("an argv");
    assert!(
        !plain.contains(&program.display().to_string()),
        "a plain wrap names no program: {plain:?}"
    );
    let _ = std::fs::remove_dir_all(&project);
}

/// A launch whose program is known is a process its CLIENT owns, so its argv may not ask the
/// helper to die with the parent: `PR_SET_PDEATHSIG` names the thread that forked, and a client
/// starts its server from one that ends as soon as the start returns.
#[test]
fn a_launch_its_client_owns_does_not_die_with_the_thread_that_started_it() {
    let project = std::env::temp_dir().join(format!("confine-owned-{}", std::process::id()));
    std::fs::create_dir_all(&project).expect("a project directory");
    let boundary = Boundary {
        view: ViewSpec::project_only(&project),
        ..boundary_with(vec![])
    };
    let b = Bwrap {
        helper: PathBuf::from("/usr/bin/bwrap"),
        boundary,
    };
    let plan = ConfinePlan {
        cwd: &project,
        env: &[],
    };

    let launch = b.wrap_program(&plan, None).expect("an argv");
    assert!(
        !launch.iter().any(|a| a == "--die-with-parent"),
        "a client owns its server, not the thread that forked it: {launch:?}"
    );
    // Everything else about the boundary is the same argv: the session, the namespaces, the view.
    assert!(launch.iter().any(|a| a == "--new-session"), "{launch:?}");
    assert!(launch.iter().any(|a| a == "--unshare-pid"), "{launch:?}");

    // A job still asks for it: its thread is the daemon's, and the flag is a third mechanism.
    let job = b.wrap(&plan).expect("an argv");
    assert!(
        job.iter().any(|a| a == "--die-with-parent"),
        "a job dies with the harness: {job:?}"
    );
    let _ = std::fs::remove_dir_all(&project);
}

/// The first hit for `name` on this process's `PATH`, resolved the way the note resolves it.
fn on_path(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|d| d.join(name))
        .find(|p| p.is_file())
}

/// And the guard that makes the two above real: a view that contains every program on this
/// PATH leaves nothing to assert, and that is a failure rather than a pass.
#[test]
#[should_panic(expected = "no program on this PATH is outside the fixture's view")]
fn a_fixture_that_finds_no_program_outside_fails_instead_of_passing() {
    let mut view = ViewSpec::project_only(std::env::temp_dir());
    for dir in std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()) {
        view = view.granting(Grant::ReadOnly {
            path: dir,
            why: "the fixture puts everything this process can run in the view".into(),
        });
    }
    a_program_outside(&view);
}

#[test]
fn an_absence_note_names_the_grant_that_would_allow_the_path_in() {
    // The grant is the only thing that changes the answer, so a note that stops at "absent"
    // leaves the model with no move but to ask again.
    let project = std::env::temp_dir().join(format!("letibot-view-{}", std::process::id()));
    std::fs::create_dir_all(&project).expect("fixture project");
    let b = a_boundary_over(&project);
    let real = a_dir_outside(&b.view);
    let file = real.join("config.toml");
    let said = format!("cat: {}: No such file or directory", file.display());

    let notes = b.absence_notes(&said);
    assert_eq!(notes.len(), 1, "{notes:?}");
    let n = &notes[0];
    assert!(n.contains(&file.display().to_string()), "{n}");
    assert!(n.contains("`ReadOnly` binds"), "{n}");
    assert!(n.contains("reach the transcript"), "{n}");

    // A granted path is in the view, so there is nothing absent to report about it.
    let granted = Boundary {
        view: ViewSpec::project_only(&project).granting(Grant::ReadOnly {
            path: real.clone(),
            why: "the fixture's own directory".into(),
        }),
        ..boundary_with(vec![])
    };
    assert!(granted.absence_notes(&said).is_empty());
}

#[test]
fn a_missing_program_is_named_as_the_path_the_view_does_not_contain() {
    // `cargo: command not found` names no path at all, so the scan found nothing and the
    // model was left reading the boundary as a broken toolchain.
    let project = std::env::temp_dir().join(format!("letibot-view-cmd-{}", std::process::id()));
    std::fs::create_dir_all(&project).expect("fixture project");
    let b = a_boundary_over(&project);
    let (name, program) = a_program_outside(&b.view);
    for said in [
        format!("{name}: command not found"),
        // What this box's `/bin/sh` really prints, measured rather than assumed.
        format!("/bin/sh: 1: {name}: not found"),
    ] {
        let notes = b.absence_notes(&said);
        assert_eq!(notes.len(), 1, "{said}: {notes:?}");
        let n = &notes[0];
        assert!(n.contains(&program.display().to_string()), "{said}: {n}");
        assert!(n.contains("`ReadOnly` binds"), "{said}: {n}");
        assert!(n.contains("reach the transcript"), "{said}: {n}");
    }
    // A name this host does not have is a typo, and a typo must not become a claim about
    // the boundary.
    assert!(
        b.absence_notes("nosuchtool_xyz: command not found")
            .is_empty()
    );
}

/// The note promises a grant, so the door that raises grants must name the same path. A
/// A container's own paths are not this host's: `ls /hosttmp/c-*` failing inside
/// `docker run -v /tmp:/hosttmp` must not ask the operator to grant `/hosttmp/c-*`.
#[test]
fn a_path_this_host_does_not_have_raises_no_grant_card() {
    let project = std::env::temp_dir().join(format!("letibot-view-host-{}", std::process::id()));
    std::fs::create_dir_all(&project).expect("fixture project");
    let b = a_boundary_over(&project);
    for said in [
        "ls: cannot access '/hosttmp/c-*': No such file or directory",
        "cat: /letibot-no-such-dir-anywhere/x: No such file or directory",
    ] {
        assert!(b.outside_paths(said).is_empty(), "{said}");
    }
    let _ = std::fs::remove_dir_all(&project);
}

/// missing program folded into the note and not into the ask leaves the model waiting for a
/// decision nobody was asked for.
#[test]
fn a_missing_program_is_a_path_the_grant_card_is_raised_for() {
    let project = std::env::temp_dir().join(format!("letibot-view-grant-{}", std::process::id()));
    std::fs::create_dir_all(&project).expect("fixture project");
    let b = a_boundary_over(&project);
    let (name, program) = a_program_outside(&b.view);
    for said in [
        format!("{name}: command not found"),
        // What this box's `/bin/sh` really prints, measured rather than assumed. It names the
        // shell too, so the claim is that the program is one of the paths asked about.
        format!("/bin/sh: 1: {name}: not found"),
    ] {
        let asked = b.outside_paths(&said);
        assert!(
            asked.contains(&program),
            "{said}: the note names {}, so the grant door has to ask about it: it asked \
                 about {asked:?}",
            program.display()
        );
    }
    // A typo is not a path: nothing is asked about it, and nothing is said.
    assert!(
        b.outside_paths("nosuchtool_xyz: command not found")
            .is_empty()
    );
}

#[test]
fn an_agent_socket_is_forwardable_and_a_key_file_is_not() {
    // The subtle credential case as a test: the mechanism accepts a socket and refuses
    // anything else, because usable-without-readable is a property of the socket.
    let dir = std::env::temp_dir().join(format!("letibot-agent-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    let key = dir.join("id_rsa");
    std::fs::write(&key, "-----BEGIN OPENSSH PRIVATE KEY-----\n").expect("fixture key");

    // Not a socket: refused, with the mechanism named. The variable is this test's for its whole
    // run, under the one env lock, so no parallel test of this binary reads it half-set.
    let mut env = letibot_testenv::EnvGuard::lock();
    env.set("SSH_AUTH_SOCK", &key);
    let e = Grant::agent_from_env("authorised ssh").unwrap_err();
    let m = format!("{e}");
    assert!(m.contains("not a socket"), "{m}");
    assert!(m.contains("Nothing was bound"), "{m}");

    // Absent: refused, and the refusal names ssh-agent rather than a bind.
    env.remove("SSH_AUTH_SOCK");
    let e = Grant::agent_from_env("authorised ssh").unwrap_err();
    let m = format!("{e}");
    assert!(m.contains("ssh-add"), "{m}");
    assert!(m.contains("never the key"), "{m}");
    // And it names the SECOND decision the authorised case needs, in words a model can act
    // on rather than the enum it is built from.
    assert!(m.contains("second decision"), "{m}");
    for internal in ["Egress::Host", "§"] {
        assert!(!m.contains(internal), "{m}");
    }

    // A real socket is accepted and bound at a fixed path, so the operator's
    // `/run/user/<uid>` path does not travel.
    let sock = dir.join("agent.sock");
    let _ = std::fs::remove_file(&sock);
    let l = std::os::unix::net::UnixListener::bind(&sock).expect("bind agent socket");
    env.set("SSH_AUTH_SOCK", &sock);
    let g = Grant::agent_from_env("the operator said `ssh build-box`").expect("socket");
    assert!(matches!(g, Grant::AgentSocket { .. }));
    assert!(g.line().contains("NOT readable"), "{}", g.line());
    assert!(g.line().contains(AGENT_SOCKET), "{}", g.line());
    drop(l);
    // The guard puts `SSH_AUTH_SOCK` back when it drops.
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_argv_puts_the_project_in_and_leaves_the_home_directory_out() {
    let view = ViewSpec::project_only("/home/dead/Projects/letibot");
    let a = build_argv(
        Path::new("/usr/bin/bwrap"),
        &view,
        &Egress::Denied,
        &ConfinePlan {
            cwd: Path::new("/home/dead/Projects/letibot/crates"),
            env: &[("CARGO_TERM_COLOR".into(), "never".into())],
        },
    );
    let joined = a.join(" ");
    for f in [
        "--unshare-user",
        "--unshare-pid",
        "--unshare-net",
        "--unshare-ipc",
        "--unshare-uts",
        "--unshare-cgroup",
        "--die-with-parent",
        "--new-session",
        "--clearenv",
    ] {
        assert!(joined.contains(f), "missing {f} in {joined}");
    }
    // The project is bound read-write at its own path.
    let i = a.iter().position(|x| x == "--bind").expect("a --bind");
    assert_eq!(a[i + 1], "/home/dead/Projects/letibot");
    assert_eq!(a[i + 2], "/home/dead/Projects/letibot");
    // `$HOME` is NOT the operator's home, and the operator's home is not bound.
    let home = a.iter().position(|x| x == "HOME").expect("HOME is set");
    assert_eq!(a[home + 1], TMPFS_HOME);
    assert!(
        !a.iter().any(|x| x == "/home/dead"),
        "the operator's home must never be an argument: {joined}"
    );
    // The caller's env survives `--clearenv`, because it is re-declared.
    assert!(joined.contains("CARGO_TERM_COLOR never"), "{joined}");
    // The command is separated from the options by `--`, so a command beginning with a
    // dash is a command.
    assert_eq!(a.last().map(String::as_str), Some("--"));
}

#[test]
fn declared_egress_drops_the_network_unshare_and_binds_the_resolver() {
    let view = ViewSpec::project_only("/proj");
    let denied = build_argv(
        Path::new("/usr/bin/bwrap"),
        &view,
        &Egress::Denied,
        &ConfinePlan {
            cwd: Path::new("/proj"),
            env: &[],
        },
    );
    let host = build_argv(
        Path::new("/usr/bin/bwrap"),
        &view,
        &Egress::Host {
            why: "authorised".into(),
        },
        &ConfinePlan {
            cwd: Path::new("/proj"),
            env: &[],
        },
    );
    assert!(denied.iter().any(|a| a == "--unshare-net"));
    assert!(!host.iter().any(|a| a == "--unshare-net"));
    // The resolver's files come with the network and only with it.
    for p in NETWORK_ROOTS {
        assert!(host.iter().any(|a| a == p), "{p} is bound with the network");
        assert!(
            !denied.iter().any(|a| a == p),
            "{p} is not bound without it"
        );
    }
    // Those two differences, and only those: everything else is identical.
    let d: Vec<&String> = denied.iter().filter(|a| *a != "--unshare-net").collect();
    let mut h: Vec<&String> = Vec::new();
    let mut i = 0;
    while i < host.len() {
        if host[i] == "--ro-bind-try" && NETWORK_ROOTS.contains(&host[i + 1].as_str()) {
            i += 3;
            continue;
        }
        h.push(&host[i]);
        i += 1;
    }
    assert_eq!(d, h);
}

#[test]
fn a_boundary_a_child_can_unshare_out_of_is_not_confined() {
    // An open seal fails `complete()` rather than merely making the boundary partial:
    // "partial" implies the rest still holds, and this is what makes the rest hold.
    let mut b = boundary_with(vec![]);
    assert!(b.complete());
    b.seals.insert(
        SealKind::NestedNamespaces,
        Seal::Open {
            why: "`unshare -U true` inside the boundary SUCCEEDED".into(),
        },
    );
    assert!(!b.complete(), "an open seal is not a boundary");
    let d = b.describe();
    assert!(d.contains("NOT CONFINED"), "{d}");
    assert!(d.contains("seal is open"), "{d}");
    assert!(d.contains("**OPEN**"), "{d}");
    assert!(d.contains("cannot `unshare` itself back out"), "{d}");
}

#[test]
fn a_seal_that_could_not_be_tested_is_partial_and_never_held() {
    // An absent measurement is not a passing one: it still confines, because the
    // namespaces were measured, but the disclosure must not read as fully checked.
    let mut b = boundary_with(vec![]);
    b.seals.insert(
        SealKind::NestedNamespaces,
        Seal::Unverified {
            why: "`unshare` is not in this view".into(),
        },
    );
    assert!(b.complete(), "unknown is not open");
    assert!(b.partial(), "and unknown is not held either");
    let d = b.describe();
    assert!(d.contains("PARTIALLY"), "{d}");
    assert!(d.contains("UNVERIFIED"), "{d}");
}

#[test]
fn the_seals_are_tested_and_a_missing_verdict_is_unknown_not_ok() {
    // The parse, which is where "an absent measurement counts as a pass" would creep in.
    let held = parse_seals("ns user user:[1]\nseal nested held\nseal nnp 1\n");
    assert!(held[&SealKind::NestedNamespaces].held());
    assert!(held[&SealKind::NoNewPrivs].held());

    let open = parse_seals("seal nested open\nseal nnp 0\n");
    assert!(matches!(
        open[&SealKind::NestedNamespaces],
        Seal::Open { .. }
    ));
    assert!(matches!(open[&SealKind::NoNewPrivs], Seal::Open { .. }));

    // Nothing at all: unknown, both of them.
    let silent = parse_seals("ns user user:[1]\n");
    for k in SealKind::ALL {
        assert!(
            matches!(silent[&k], Seal::Unverified { .. }),
            "{k} must be unknown, not held"
        );
    }
    // `unshare` absent from the view is its own reason, and it names the independent
    // mechanism without claiming that mechanism as a measurement.
    let no_tool = parse_seals("seal nested unverified\nseal nnp 1\n");
    let Seal::Unverified { why } = &no_tool[&SealKind::NestedNamespaces] else {
        panic!("expected unverified");
    };
    assert!(why.contains("assert-userns-disabled"), "{why}");
    assert!(why.contains("not a measurement"), "{why}");
}

#[test]
fn the_argv_seals_the_boundary_and_asserts_the_seal_took() {
    let a = build_argv(
        Path::new("/usr/bin/bwrap"),
        &ViewSpec::project_only("/proj"),
        &Egress::Denied,
        &ConfinePlan {
            cwd: Path::new("/proj"),
            env: &[],
        },
    );
    assert!(a.iter().any(|x| x == "--disable-userns"), "{a:?}");
    assert!(
        a.iter().any(|x| x == "--assert-userns-disabled"),
        "the request must be checked by the helper too: {a:?}"
    );
}

#[test]
fn a_helper_setup_failure_is_not_reported_as_the_commands_answer() {
    // The shape that is easy to miss: the wrong answer here is not `ok`, it is "the
    // command ran and exited non-zero".
    let dir = std::env::temp_dir();
    let b = Bwrap {
        helper: PathBuf::from("/usr/bin/bwrap"),
        boundary: Boundary {
            view: ViewSpec::project_only(&dir),
            ..boundary_with(vec![])
        },
    };
    let n = b
        .launcher_failure("bwrap: Can't bind mount /nope on /nope: No such file\n")
        .expect("a bwrap diagnostic is a launcher failure");
    assert!(n.contains("NOT the command's answer"), "{n}");
    assert!(n.contains("may never have run"), "{n}");
    // And ordinary output is not misread as one.
    assert!(
        b.launcher_failure("error: could not compile `x`\n")
            .is_none()
    );
    assert!(b.launcher_failure("").is_none());
}

#[test]
fn a_views_own_paths_are_made_real_so_a_mask_never_hangs_off_a_link() {
    // bwrap creates a mount's DESTINATION through the spelling it is handed, so one mask hanging
    // off a link refuses the whole argv with `Can't mkdir parents`, e.g. a `$HOME` under a scratch
    // root's `/tmp/lbt-<pid>` link.
    let dir = std::env::temp_dir().join(format!("letibot-realpaths-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let real = dir.join("real");
    std::fs::create_dir_all(real.join("home")).expect("a home");
    let link = dir.join("link");
    std::os::unix::fs::symlink(&real, &link).expect("a link to it");
    // A store that is NOT there, spelled through the link: it must still be masked, and at the
    // path the view really holds.
    let view = ViewSpec::project_only(real.clone())
        .with_home(HomeView::Dir(link.join("home")))
        .wide()
        .masking([link.join("home/.gitconfig")]);
    let view = prepared(view).expect("the view is built");
    let want = real
        .canonicalize()
        .expect("the real tree")
        .join("home/.gitconfig");
    assert!(
        view.masked.contains(&want),
        "the mask is the real path, not the link: {:?}",
        view.masked
    );
    assert!(
        !view.masked.iter().any(|p| p.starts_with(&link)),
        "nothing in the view is left spelled through the link: {:?}",
        view.masked
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_name_a_view_keeps_inside_a_covered_dir_is_kept_as_the_program_spells_it() {
    // The last component of a `kept` entry is often a symlink (an agent socket under
    // `/run/user/<uid>/…`, `~/.cargo` -> `/data/cargo`). Canonicalising the WHOLE path would move
    // the bind to the target, and the name the tools use would answer ENOENT.
    let dir = std::env::temp_dir().join(format!("letibot-keepname-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let project = dir.join("project");
    std::fs::create_dir_all(&project).expect("a project");
    let real = dir.join("real");
    std::fs::create_dir_all(real.join("run")).expect("a runtime dir");
    let link = dir.join("link");
    std::os::unix::fs::symlink(&real, &link).expect("a link to it");
    // A file the link's target holds, and a socket that is itself a link into it.
    let socket_target = real.join("run/agent.1000");
    std::fs::write(&socket_target, "").expect("a socket's stand-in");
    let socket = real.join("run/agent.sock");
    std::os::unix::fs::symlink(&socket_target, &socket).expect("the socket's own link");
    // The cargo directory is a link too, and it is the grant.
    let cargo_real = dir.join("data/cargo");
    std::fs::create_dir_all(&cargo_real).expect("a cargo home");
    let cargo = real.join("home/.cargo");
    std::fs::create_dir_all(real.join("home")).expect("a home");
    std::os::unix::fs::symlink(&cargo_real, &cargo).expect("a link to the cargo home");

    let view = ViewSpec::project_only(project.clone())
        // The covered dir is spelled through the OUTER link: it must still be made real.
        .covering(link.join("run"), [link.join("run/agent.sock")])
        .granting(Grant::ReadOnly {
            path: link.join("home/.cargo"),
            why: "the toolchain".into(),
        });
    let view = prepared(view).expect("the view is built");
    let run_dir = real.canonicalize().expect("the real tree").join("run");
    assert_eq!(
        view.covered[0].dir, run_dir,
        "the covered dir itself is made real, so the tmpfs is not hung off a link"
    );
    assert_eq!(
        view.covered[0].kept,
        vec![run_dir.join("agent.sock")],
        "the kept name survives inside the covered dir: {:?}",
        view.covered[0].kept
    );
    assert_eq!(
        view.grants[0].path(),
        run_dir.parent().unwrap().join("home/.cargo"),
        "and the grant keeps the name the toolchain is found under: {:?}",
        view.grants[0].path()
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn every_bind_in_a_wide_view_has_a_source_that_is_there() {
    // bwrap refuses the whole argv when a bind's SOURCE is missing, so one dotfile the operator
    // does not have would stop the session from opening: nothing may be bound from itself.
    use crate::exec::seat;
    let dir = std::env::temp_dir().join(format!("letibot-missdot-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let home = dir.join("operator");
    std::fs::create_dir_all(&home).expect("a bare home");
    std::fs::create_dir_all(dir.join("project")).expect("a project");
    for rel in crate::secrets::SEAT_READ_ONLY {
        assert!(
            !home.join(rel).exists(),
            "the fixture home is meant to be bare"
        );
    }
    let wide = seat::seat_for_level(
        seat::Level::Wide,
        &crate::mode::Mode::WRITES_ALLOWED,
        "this machine",
        &[] as &[&str],
        &home,
        None,
    );
    let mut view = ViewSpec::project_only(dir.join("project"))
        .with_home(HomeView::Dir(home.clone()))
        .wide()
        .masking(wide.masked.iter().cloned());
    for p in seat::wide_protected(&home) {
        view = view.protecting(p);
    }
    // `[boundary]` naming a dotfile of the operator's own that this home does not have: an
    // operator whose `leticode.toml` grants `~/.gitconfig` meets it whenever the daemon's home is
    // not theirs, which is what a gate's fixture home is.
    view = view.granting(Grant::ReadOnly {
        path: home.join(".gitconfig"),
        why: "the identity a commit is recorded under".into(),
    });
    let argv = build_argv_with(
        Path::new("/usr/bin/bwrap"),
        &view,
        &Egress::Denied,
        &ConfinePlan {
            cwd: &dir,
            env: &[],
        },
        Session::Detached,
    );
    for i in 0..argv.len() {
        // `--ro-bind-try` is the one form bwrap tolerates a missing source for.
        if !matches!(argv[i].as_str(), "--ro-bind" | "--bind" | "--dev-bind") {
            continue;
        }
        let source = Path::new(&argv[i + 1]);
        assert!(
            source.exists(),
            "{} {:?} has no source: {}",
            argv[i],
            source,
            argv.join(" ")
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_readback_that_matches_the_harness_is_not_a_boundary() {
    // The parse and the comparison, without a helper: this is what decides `Entered` from
    // `NotEntered`, and it is what would let a hard-coded `confined` through if wrong.
    let inside = parse_readback("ns user user:[42]\nns mnt mnt:[43]\nnoise\nns pid\n");
    assert_eq!(inside.get("user"), Some(&"user:[42]".to_string()));
    assert_eq!(inside.get("mnt"), Some(&"mnt:[43]".to_string()));
    assert_eq!(
        inside.get("pid"),
        None,
        "a line with no inode is not a reading"
    );
    assert!(parse_readback("total nonsense").is_empty());
}

#[test]
fn a_missing_helper_is_a_refusal_that_names_the_kernel_policy_too() {
    // The refusal has to be actionable: the interesting half is not "install bubblewrap"
    // but why a direct unshare is not the answer.
    let mut env = letibot_testenv::EnvGuard::lock();
    env.set(BWRAP_ENV, "/nonexistent/bwrap");
    let e = find_helper().unwrap_err();
    env.remove(BWRAP_ENV);
    let m = format!("{e}");
    assert!(m.contains("/nonexistent/bwrap"), "{m}");
    assert!(m.contains("was NOT run"), "{m}");
}

/// The row's conditional, decided from what the directory actually holds: systemd's own proxy
/// drop-in (or nothing OpenSSH would read) is dropped in favour of an empty filesystem, and the
/// operator's own drop-in is copied to a file this user owns instead. The copy is what OpenSSH will
/// accept inside the view's user namespace, where the host's root is nobody.
#[test]
fn a_drop_in_directory_is_emptied_only_when_it_holds_only_systemds() {
    let dir = std::env::temp_dir().join(format!("letibot-dropins-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let systemd = dir.join("systemd");
    let operator = dir.join("operator");
    let empty = dir.join("empty");
    let gone = dir.join("gone");
    let temp = dir.join("temp");
    for d in [&systemd, &operator, &empty, &temp] {
        std::fs::create_dir_all(d).expect("a fixture directory");
    }
    std::fs::write(
        systemd.join(SYSTEMD_SSH_PROXY_DROP_IN),
        "Host *.host\n  ProxyCommand none\n",
    )
    .expect("systemd's drop-in");
    std::fs::write(operator.join(SYSTEMD_SSH_PROXY_DROP_IN), "Host *.host\n").expect("one");
    std::fs::write(
        operator.join("50-lab.conf"),
        "Host lab*\n  ProxyJump jump\n",
    )
    .expect("the operator's own drop-in");

    assert_eq!(
        drop_in_cover(&systemd, &temp, true),
        DropIns::Empty,
        "systemd's proxy drop-in is the one nothing is lost by dropping"
    );
    assert_eq!(
        drop_in_cover(&empty, &temp, true),
        DropIns::Empty,
        "a directory with no `*.conf` in it loses nothing by being emptied"
    );
    assert_eq!(
        drop_in_cover(&gone, &temp, true),
        DropIns::Nothing,
        "bwrap would make the mount point in the operator's real tree"
    );
    assert_eq!(
        drop_in_cover(&operator, &temp, false),
        DropIns::Nothing,
        "an argv for another machine can bind no copy this one made"
    );

    // The operator's own stanza is kept, byte for byte, in a directory this user owns.
    let DropIns::Copy(copy) = drop_in_cover(&operator, &temp, true) else {
        panic!("an operator's drop-in is copied, not dropped")
    };
    assert_eq!(
        std::fs::read_to_string(copy.join("50-lab.conf")).expect("the copy is readable"),
        "Host lab*\n  ProxyJump jump\n",
        "the copy is the operator's own words"
    );
    assert!(
        copy.join(SYSTEMD_SSH_PROXY_DROP_IN).is_file(),
        "and systemd's beside it: ssh may still read what it reads today"
    );
    // Readable by the user who runs ssh and not writable by anybody else, which is what OpenSSH
    // checks; the operator's own file is 0644 here, but a 0600 or 0666 one would not do.
    use std::os::unix::fs::PermissionsExt;
    let mode = std::fs::metadata(copy.join("50-lab.conf"))
        .expect("a copied file")
        .permissions()
        .mode();
    assert_eq!(mode & 0o022, 0, "a copy ssh will accept: {mode:o}");
    // Rebuilt only when the originals change: a copy per spawn would be a directory per call.
    let again = drop_in_cover(&operator, &temp, true);
    assert_eq!(again, DropIns::Copy(copy), "the copy is reused");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The decision as the argv carries it: a `--tmpfs` for a directory that holds nothing worth
/// reading, the user-owned copy bound over the directory when it holds the operator's own drop-in,
/// and no mount at all when there is no directory. This is the half a Mac can prove; the other half,
/// that `ssh -G` then parses inside the view, is the Linux test below.
#[test]
fn the_argv_carries_the_drop_in_mount_the_decision_chose() {
    let dir = std::env::temp_dir().join(format!("letibot-dropin-argv-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let systemd = dir.join("systemd");
    let operator = dir.join("operator");
    let temp = dir.join("temp");
    for d in [&systemd, &operator, &temp] {
        std::fs::create_dir_all(d).expect("a fixture directory");
    }
    std::fs::write(systemd.join(SYSTEMD_SSH_PROXY_DROP_IN), "Host *.host\n").expect("one");
    std::fs::write(operator.join("50-lab.conf"), "Host lab*\n").expect("the operator's own");
    let said = |a: &[Piece]| -> Vec<String> {
        a.iter()
            .map(|p| match p {
                Piece::Literal(s) => s.clone(),
                Piece::Shell(s) => s.clone(),
            })
            .collect()
    };

    let mut a: Vec<Piece> = Vec::new();
    cover_drop_ins(&mut a, &systemd, &temp, true);
    assert_eq!(
        said(&a),
        vec!["--tmpfs".to_string(), systemd.display().to_string()],
        "only systemd's drop-in: an empty filesystem of the command's own"
    );

    let mut a: Vec<Piece> = Vec::new();
    cover_drop_ins(&mut a, &operator, &temp, true);
    let rendered = said(&a);
    let copy = temp.join("letibot-ssh-config.d").display().to_string();
    assert_eq!(
        rendered,
        vec![
            "--ro-bind".to_string(),
            copy,
            operator.display().to_string()
        ],
        "the operator's own drop-in is bound from a copy this user owns"
    );

    let mut a: Vec<Piece> = Vec::new();
    cover_drop_ins(&mut a, &dir.join("gone"), &temp, true);
    assert!(a.is_empty(), "no directory, no mount: {:?}", said(&a));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Cover `dir` with an empty filesystem of the command's own, and mount nothing over one that is
/// not there: bwrap would make the missing mount point in the operator's `/etc`.
#[test]
fn cover_empty_mounts_only_a_directory_that_is_there() {
    let dir = std::env::temp_dir().join(format!("letibot-cover-empty-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("there")).expect("a directory");
    let mut a: Vec<Piece> = Vec::new();
    cover_empty(&mut a, &dir.join("there"));
    let said: Vec<String> = a
        .iter()
        .map(|p| match p {
            Piece::Literal(s) => s.clone(),
            Piece::Shell(s) => s.clone(),
        })
        .collect();
    assert_eq!(
        said,
        vec![
            "--tmpfs".to_string(),
            dir.join("there").display().to_string()
        ],
        "a directory that is there is emptied: {said:?}"
    );
    let mut a: Vec<Piece> = Vec::new();
    cover_empty(&mut a, &dir.join("gone"));
    assert!(a.is_empty(), "an absent one gets no mount: {a:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The row's acceptance test: `ssh -G` PARSES inside the wide view. The defect is the Linux user
/// namespace's - every root-owned file shows as uid 65534 there, and OpenSSH refuses an included
/// file owned by neither root nor the user: `Bad owner or permissions on
/// /etc/ssh/ssh_config.d/20-systemd-ssh-proxy.conf`, so every `ssh` from a wide seat failed before
/// it reached a host. This runs the argv [`pieces_of`] builds for a wide view with `ssh -G` in it,
/// the way the operator reproduced it, and reads ssh's own answer.
///
/// It is `#[cfg(target_os = "linux")]` because the behaviour is: on a box without `bwrap` or
/// without user namespaces the skip says so and is not a pass.
#[cfg(target_os = "linux")]
#[test]
fn ssh_g_parses_in_the_wide_views_argv() {
    let dir = std::env::temp_dir().join(format!("letibot-ssh-g-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let home = dir.join("operator");
    std::fs::create_dir_all(&home).expect("a bare home");
    std::fs::create_dir_all(dir.join("project")).expect("a project");
    // Both halves of the apparatus: the helper, and a user namespace this kernel lets it make.
    let helper = find_helper().ok();
    let userns = helper.as_deref().is_some_and(bwrap_can_unshare_user);
    let Some(_) = letibot_tokencore::apparatus::present(
        "bwrap, a user namespace and an ssh to run inside it",
        helper.is_some() && userns && has_ssh(),
    ) else {
        return;
    };
    let helper = helper.expect("a helper");
    let view = ViewSpec::project_only(dir.join("project"))
        .with_home(HomeView::Dir(home))
        .wide();
    let mut argv = build_argv(
        &helper,
        &view,
        &Egress::Denied,
        &ConfinePlan {
            cwd: &dir,
            env: &[],
        },
    );
    argv.extend([
        "ssh".to_string(),
        "-G".to_string(),
        "example.invalid".to_string(),
    ]);
    let out = std::process::Command::new(&argv[0])
        .args(&argv[1..])
        .current_dir(&dir)
        .output()
        .expect("the helper runs");
    let said = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        !said.contains("Bad owner or permissions"),
        "ssh refused an included drop-in inside the view: {said}\n\nargv: {}",
        argv.join(" ")
    );
    assert!(
        out.status.success(),
        "`ssh -G` did not parse in the wide view: {said}"
    );
    assert!(
        said.contains("hostname example.invalid"),
        "`ssh -G` answered its own dump: {said}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// Can this kernel's `bwrap` make a user namespace? The defect the acceptance test measures IS the
/// user namespace's, so the helper being on `PATH` is not enough: `--unshare-user` is the flag whose
/// effect the test is about, and a host that refuses it (or an AppArmor profile that denies it) is
/// absent apparatus rather than a red.
#[cfg(target_os = "linux")]
fn bwrap_can_unshare_user(helper: &Path) -> bool {
    std::process::Command::new(helper)
        .args(["--unshare-user", "--ro-bind", "/", "/", "true"])
        .output()
        .is_ok_and(|o| o.status.success())
}

/// Is there an `ssh` to run inside the view? `-V` writes its version to stderr and exits 0.
#[cfg(target_os = "linux")]
fn has_ssh() -> bool {
    std::process::Command::new("ssh")
        .arg("-V")
        .output()
        .is_ok_and(|o| o.status.success())
}

/// The two refusals a model met inside the wide seat, and what each sentence must carry: the cause
/// (a user namespace maps a foreign identity to `nobody`), the remedy, and - for `ssh` - the
/// workaround that must NOT be taken, because the last session took it and turned host-key
/// checking off for the rest of its work.
#[test]
fn a_seats_ownership_refusals_name_their_cause_and_their_remedy() {
    let ssh = "/usr/bin/ssh: Bad owner or permissions on /home/dead/.ssh/config\n";
    let note = seat_ownership_note(ssh).expect("the ssh refusal is read");
    assert!(note.contains("Bad owner or permissions"), "{note}");
    assert!(
        note.contains("user namespace") && note.contains("nobody:nogroup"),
        "the cause is the namespace's mapping, not the file's mode: {note}"
    );
    assert!(
        note.contains("StrictHostKeyChecking=no"),
        "the workaround that must not be taken is named, so it is refused rather than found: \
         {note}"
    );
    assert!(
        note.contains("chown") || note.contains("outside the seat"),
        "the remedy is on the box, outside the seat: {note}"
    );

    // And the other half: a shared cache, which is the same root and gets a PER-USER answer.
    let cache =
        "ccache: error: Failed to create temporary file in /var/cache/ccache: Permission denied\n";
    let note = seat_ownership_note(cache).expect("the cache refusal is read");
    assert!(
        note.contains("CCACHE_DIR=$HOME/.cache/ccache"),
        "a per-user cache is named: {note}"
    );
    assert!(
        note.contains("nobody:nogroup") && note.contains("user namespace"),
        "and it says why the shared one cannot be: {note}"
    );
    assert!(
        note.contains("Do not `chmod 777` the shared one"),
        "the workaround that would break every session on the box is refused by name: {note}"
    );
    // A command with neither sentence gets nothing said about it.
    assert!(
        seat_ownership_note("ok\n42 files changed\n").is_none(),
        "no refusal, no note"
    );
}

/// A machine under a temporary directory: a workspace with a file in it, a log directory beside it
/// (both inside `dir`, so `dir` is a real directory that HOLDS the workspace), and `dir` itself.
struct Ground {
    dir: PathBuf,
    work: PathBuf,
    logs: PathBuf,
}

impl Ground {
    fn new(tag: &str) -> Ground {
        let dir = std::env::temp_dir().join(format!(
            "letibot-read-narrowing-{}-{tag}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let work = dir.join("work");
        let logs = dir.join("logs");
        std::fs::create_dir_all(&work).expect("a workspace");
        std::fs::create_dir_all(&logs).expect("a log directory");
        std::fs::write(work.join("notes.md"), "one line\n").expect("a file in the workspace");
        Ground { dir, work, logs }
    }
}

impl Drop for Ground {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// THE REPORT'S DEFECT, at the level of the argv: a read grant for the workspace, and one for a path
/// inside it, must not put a `--ro-bind` over a writable path. At the base the grant was in the list
/// and the argv carried `--ro-bind-try <workspace> <workspace>` after its `--bind`, which is `EROFS`
/// for every later write - the session could not build or test, and nothing asked.
#[test]
fn a_read_grant_over_a_writable_path_is_not_in_the_argv_at_all() {
    let g = Ground::new("inside");
    let base = ViewSpec::project_only(g.work.clone());
    let cwd = g.work.clone();
    let before = argv_of(&base, &cwd);

    // Through the door every grant takes: neither of these is added to the view.
    let granted = base
        .clone()
        .granting(Grant::ReadOnly {
            path: g.work.clone(),
            why: "the card offered the workspace".into(),
        })
        .granting(Grant::ReadOnly {
            path: g.work.join("notes.md"),
            why: "the card offered a file in the workspace".into(),
        });
    assert!(
        granted.grants.is_empty(),
        "a read grant over a writable path adds nothing and is not kept: {:?}",
        granted.grants
    );
    assert_eq!(argv_of(&granted, &cwd), before, "the argv did not move");
    assert_no_writable_is_read_only(&granted, &argv_of(&granted, &cwd));

    // And the ASSEMBLY is monotone on its own, for a view built by neither door: a `ViewSpec` can be
    // spelled with any list at all, so the bind list must hold the rule by itself.
    let by_hand = ViewSpec {
        grants: vec![
            Grant::ReadOnly {
                path: g.work.clone(),
                why: "hand-built".into(),
            },
            Grant::ReadOnly {
                path: g.work.join("notes.md"),
                why: "hand-built".into(),
            },
        ],
        ..base.clone()
    };
    let argv = argv_of(&by_hand, &cwd);
    assert!(
        !argv
            .windows(3)
            .any(|w| w[0] == "--ro-bind-try" && w[1] == g.work.display().to_string()),
        "no read-only bind over the workspace: {}",
        argv.join(" ")
    );
    assert_no_writable_is_read_only(&by_hand, &argv);
    // And the workspace is still the writable `--bind` it was.
    let last = last_bind_at(&argv);
    let at = last
        .iter()
        .find(|(_, _, d)| *d == g.work)
        .unwrap_or_else(|| panic!("the workspace is bound at all: {}", argv.join(" ")));
    assert!(at.0.starts_with("--bind"), "{}", argv.join(" "));
}

/// A read grant of a directory that HOLDS the workspace is a real widening - the reads beside the
/// workspace - and it must not take the workspace's write away with it: the bind covers everything
/// under its destination, so the writable root is bound again after it.
#[test]
fn a_read_grant_of_the_workspaces_parent_leaves_the_workspace_writable() {
    let g = Ground::new("above");
    let view = ViewSpec::project_only(g.work.clone()).granting(Grant::ReadOnly {
        path: g.dir.clone(),
        why: "the card offered the directory the reads named".into(),
    });
    assert!(
        view.grants.iter().any(|x| x.path() == g.dir.as_path()),
        "a directory above the workspace is still granted: the reads beside it are reach"
    );
    let argv = argv_of(&view, &g.work);
    assert_no_writable_is_read_only(&view, &argv);
    let last = last_bind_at(&argv);
    let at = |dest: &Path| {
        last.iter()
            .find(|(_, _, d)| d == dest)
            .unwrap_or_else(|| panic!("{} is bound at all: {}", dest.display(), argv.join(" ")))
            .0
            .clone()
    };
    assert_eq!(at(&g.dir), "--ro-bind-try", "{}", argv.join(" "));
    assert_eq!(
        at(&g.work),
        "--bind",
        "bound read-write again AFTER the read grant that covers it: {}",
        argv.join(" ")
    );
    // And it is after: bwrap takes the LAST mount for a destination, so the order is the rule.
    let mounts = binds(&argv);
    let ro = mounts
        .iter()
        .position(|(f, _, d)| f == "--ro-bind-try" && *d == g.dir)
        .expect("the read grant is bound");
    let rw = mounts
        .iter()
        .enumerate()
        .filter(|(_, (f, _, d))| f == "--bind" && *d == g.work)
        .map(|(i, _)| i)
        .next_back()
        .expect("the workspace is bound read-write");
    assert!(rw > ro, "{}", argv.join(" "));
}

/// `/permissions revoke` and the card's own undo take a grant back without a restart: the argv of
/// the view before the grant and the argv after the revoke are the same list, which is what the
/// next command sees.
#[test]
fn a_revoked_read_grant_leaves_the_argv_it_found() {
    let g = Ground::new("revoke");
    let before = ViewSpec::project_only(g.work.clone());
    let argv_before = argv_of(&before, &g.work);
    let granted = before.clone().granting(Grant::ReadOnly {
        path: g.logs.clone(),
        why: "the card offered the log directory".into(),
    });
    let argv_granted = argv_of(&granted, &g.work);
    assert_ne!(
        argv_granted, argv_before,
        "a grant of a path outside the view does add a mount"
    );
    assert_no_writable_is_read_only(&granted, &argv_granted);
    let revoked = granted.revoking(&g.logs);
    assert!(revoked.grants.is_empty(), "{:?}", revoked.grants);
    assert_eq!(
        argv_of(&revoked, &g.work),
        argv_before,
        "the view a revoke leaves is the view it found"
    );
}

/// The DESTINATION is what the last bind wins on, not the host spelling: `/var/run/x` and `/run/x`
/// are one mount target, so a read grant of one must not land read-only over a read-write grant of
/// the other. `holds_writable` compares host paths and cannot see this; the release can.
#[test]
fn a_read_grant_under_var_run_does_not_narrow_a_writable_run_grant() {
    let rw = std::path::PathBuf::from("/var/run/letibot/work");
    let ro = std::path::PathBuf::from("/run/letibot/work");
    let view = ViewSpec::project_only("/proj")
        .granting(Grant::ReadWrite {
            path: rw.clone(),
            why: "granted read-write on a card".into(),
        })
        .granting(Grant::ReadOnly {
            path: ro.clone(),
            why: "a read card named the other spelling".into(),
        });
    // The read grant is not dropped: `holds_writable` sees two different host paths.
    assert!(
        view.grants.iter().any(|g| g.path() == ro.as_path()),
        "a different spelling is not the same string: {:?}",
        view.grants
    );
    let argv = argv_of(&view, Path::new("/proj"));
    let last = last_bind_at(&argv);
    let at = last
        .iter()
        .find(|(_, _, d)| *d == ro)
        .unwrap_or_else(|| panic!("/run/letibot/work is bound at all: {}", argv.join(" ")));
    assert!(
        at.0.starts_with("--bind") && !at.0.starts_with("--ro-bind"),
        "one mount target, and the read-write grant has the last word: {} {}",
        at.0,
        argv.join(" ")
    );
}

/// The two grant doors ask `read_grant_adds_reach`, and the ARGV asks a different question - so the
/// predicate has to answer the one thing a wide view can still widen: a path STRICTLY inside the
/// masked config directory, which is the only mask whose hole is built from the grant list
/// (`config_dir::readable`). Everything else in a wide view is already there.
#[test]
fn a_wide_view_adds_reach_only_through_the_config_masks_hole() {
    let home = Path::new("/wide/operator");
    let config = home.join(".config/letibot");
    let wide = ViewSpec::project_only("/wide/project")
        .with_home(HomeView::Dir(home.to_path_buf()))
        .wide()
        .masking([config.clone()]);
    assert!(
        wide.read_grant_adds_reach(&config.join("providers.toml")),
        "a file inside the mask is exactly what `config_dir::readable` leaves through"
    );
    assert!(
        wide.read_grant_adds_reach(&config.join("keys")),
        "and a directory inside it"
    );
    assert!(
        !wide.read_grant_adds_reach(&config),
        "the directory itself is never in that hole"
    );
    assert!(
        !wide.read_grant_adds_reach(&home.join("Library/Logs")),
        "outside every mask the machine is already the view"
    );
    assert!(
        !wide.read_grant_adds_reach(home),
        "and a grant WIDER than the mask adds nothing: the mask still empties its own subtree"
    );

    // A tight view answers the other question: not already writable.
    let tight = ViewSpec::project_only("/w/tree");
    assert!(!tight.read_grant_adds_reach(Path::new("/w/tree/build")));
    assert!(tight.read_grant_adds_reach(Path::new("/elsewhere/logs")));
}

/// The re-bound writable root keeps the FLAG of the bind it repeats. A read-write grant and a stable
/// mount are `--bind-try` above, because bwrap refuses the WHOLE argv over a source that is gone; a
/// plain `--bind` here would turn that into every later command failing, which is worse than the
/// read-only root the release exists to heal.
#[test]
fn a_rebound_writable_root_keeps_the_try_flag_of_its_own_bind() {
    let g = Ground::new("try-flag");
    let shared = g.dir.join("shared");
    std::fs::create_dir_all(&shared).expect("a read-write grant of the session's");
    let view = ViewSpec::project_only(g.work.clone())
        .granting(Grant::ReadWrite {
            path: shared.clone(),
            why: "granted read-write on a card".into(),
        })
        .granting(Grant::ReadOnly {
            path: g.dir.clone(),
            why: "a read grant of a directory that holds it".into(),
        });
    let argv = argv_of(&view, &g.work);
    let mounts = binds(&argv);
    let at_shared: Vec<&(String, PathBuf, PathBuf)> =
        mounts.iter().filter(|(_, _, d)| *d == shared).collect();
    assert_eq!(
        at_shared.len(),
        2,
        "its own bind and the release: {}",
        argv.join(" ")
    );
    for (flag, _, _) in at_shared {
        assert_eq!(
            flag,
            "--bind-try",
            "a grant whose source may be gone stays a `-try` when it is re-bound: {}",
            argv.join(" ")
        );
    }
}

/// The view's own filesystems at `/tmp`, `/var/tmp`, `/run`, `/proc` and `/dev` are not the host's,
/// so a read grant naming one of them adds nothing and would only make the view's own filesystem
/// read-only. They are not bound at all - and not *released* either, because a second `--tmpfs`
/// after the grants would wipe the agent socket and everything else mounted under `/run` by then.
#[test]
fn a_read_grant_of_the_hosts_tmp_is_not_bound_at_all() {
    let g = Ground::new("tmp-destination");
    let session_tmp = g.dir.join("session-tmp");
    std::fs::create_dir_all(&session_tmp).expect("the session's own /tmp");
    for (tag, tmp) in [
        ("per-command", TmpView::PerCommand),
        ("session", TmpView::Session(session_tmp.clone())),
    ] {
        for path in ["/tmp", "/var/tmp", "/run", "/var/run", "/proc", "/dev"] {
            let view = ViewSpec::project_only(g.work.clone())
                .with_tmp(tmp.clone())
                .granting(Grant::ReadOnly {
                    path: PathBuf::from(path),
                    why: "a read card named a path the view replaces".into(),
                });
            assert!(
                !view.read_grant_adds_reach(Path::new(path)),
                "{tag}: `{path}` is the view's own filesystem, so a grant there adds nothing"
            );
            let at = mount_point(Path::new(path));
            let argv = argv_of(&view, &g.work);
            assert!(
                !argv
                    .windows(3)
                    .any(|w| w[0] == "--ro-bind-try" && Path::new(&w[2]) == at),
                "{tag}: `{path}` is bound read-only over the view's own filesystem: {}",
                argv.join(" ")
            );
        }
    }
    // And a path INSIDE the host's `/tmp` is a real widening: the host's directory appears in the
    // view, so the skip above is about the destination, not about `/tmp` as a spelling.
    let inner = ViewSpec::project_only(g.work.clone())
        .with_tmp(TmpView::Session(session_tmp))
        .granting(Grant::ReadOnly {
            path: PathBuf::from("/tmp/letibot-elsewhere"),
            why: "a directory beside the view's own /tmp".into(),
        });
    assert!(
        inner.read_grant_adds_reach(Path::new("/tmp/letibot-elsewhere")),
        "a path that is not the view's own /tmp is still a widening"
    );
}

/// Every mount in an argv whose DESTINATION is `root` or under it, as `(flag, source,
/// destination)`. Sources are `None` for the one-path mounts (`--tmpfs`, `--proc`, `--dev`).
fn mounts_under(argv: &[String], root: &Path) -> Vec<(String, Option<PathBuf>, PathBuf)> {
    let mut out = Vec::new();
    let mut i = 0;
    while i + 1 < argv.len() {
        let flag = argv[i].as_str();
        let (source, dest, step) = match flag {
            "--tmpfs" | "--proc" | "--dev" | "--remount-ro" => {
                (None, PathBuf::from(&argv[i + 1]), 2)
            }
            "--bind" | "--bind-try" | "--ro-bind" | "--ro-bind-try" | "--dev-bind"
                if i + 2 < argv.len() =>
            {
                (
                    Some(PathBuf::from(&argv[i + 1])),
                    PathBuf::from(&argv[i + 2]),
                    3,
                )
            }
            _ => {
                i += 1;
                continue;
            }
        };
        if dest == root || dest.starts_with(root) {
            out.push((flag.to_string(), source, dest));
        }
        i += step;
    }
    out
}

/// A tidied release would take every session's socket. The decision `pieces_of` makes is to SKIP a read
/// grant that lands on or under one of the view's own filesystems rather than bind it and release it -
/// because a second `--tmpfs /run` after the grants would wipe the agent socket and everything else the
/// grants loop has already mounted under `/run`. That decision was a comment until now; this pins it
/// against the assembled argv: for each root, the view's own mount and nothing else at or under it.
///
/// The rows are the ones a grant could plausibly name, including the writable corners `/dev` grew:
/// `/dev/shm`, `/dev/mqueue` and `/dev/pts` are the session's, and a `--ro-bind-try` over one of them
/// narrows it exactly as the workspace was narrowed.
#[test]
fn a_read_grant_at_or_under_the_views_own_filesystems_adds_no_mount() {
    // The project is outside every root below, so nothing the view makes for it - the project's own
    // `--bind`, a stable mount - can be mistaken for a mount a grant added.
    let project = Path::new("/proj");
    let owned: [(&str, &str, &[&str]); 5] = [
        (
            "/run",
            "--tmpfs",
            &["/run", "/run/letibot", "/run/letibot/work"],
        ),
        ("/run", "--tmpfs", &["/var/run", "/var/run/letibot"]),
        (
            "/dev",
            "--dev",
            &["/dev", "/dev/shm", "/dev/mqueue", "/dev/pts"],
        ),
        ("/proc", "--proc", &["/proc", "/proc/self", "/proc/self/fd"]),
        ("/tmp", "--tmpfs", &["/tmp"]),
    ];
    for (root, own, cases) in owned {
        for granted in cases {
            let view = ViewSpec::project_only(project)
                .with_tmp(TmpView::PerCommand)
                .granting(Grant::ReadOnly {
                    path: PathBuf::from(granted),
                    why: "a card named a path the view replaces".into(),
                });
            let argv = argv_of(&view, project);
            let under = mounts_under(&argv, Path::new(root));
            assert_eq!(
                under.len(),
                1,
                "{granted} added a mount at or under {root}, where the view's own {own} is the only \
                 one there: {}",
                argv.join(" ")
            );
            assert_eq!(under[0].0, own, "{granted}: {}", argv.join(" "));
            assert!(
                under[0].1.is_none(),
                "the view's own mount of {root} names no source: {}",
                argv.join(" ")
            );
        }
    }

    // And `/var/tmp` is the view's own too - a fresh tmpfs per command - so nothing lands at it.
    let view = ViewSpec::project_only(project)
        .with_tmp(TmpView::PerCommand)
        .granting(Grant::ReadOnly {
            path: PathBuf::from("/var/tmp"),
            why: "a card named the host's /var/tmp".into(),
        });
    assert_eq!(
        mounts_under(&argv_of(&view, project), Path::new("/var/tmp")).len(),
        1,
        "the view's own --tmpfs /var/tmp and nothing else"
    );

    // THE ASYMMETRY, pinned: `/tmp` and `/var/tmp` are exact, so a name INSIDE one of them is a real
    // widening and IS bound - the host's directory appears at that name in the session's scratch.
    for granted in ["/tmp/letibot-elsewhere", "/var/tmp/letibot-elsewhere"] {
        let view = ViewSpec::project_only(project)
            .with_tmp(TmpView::PerCommand)
            .granting(Grant::ReadOnly {
                path: PathBuf::from(granted),
                why: "a card named a directory inside the host's scratch".into(),
            });
        let argv = argv_of(&view, project);
        assert!(
            binds(&argv)
                .iter()
                .any(|(flag, src, dest)| flag == "--ro-bind-try"
                    && src == Path::new(granted)
                    && dest == Path::new(granted)),
            "{granted} is inside the view's scratch and is bound: {}",
            argv.join(" ")
        );
    }

    // And with the agent socket in the grant list - the thing the skip protects - a read grant over
    // the directory that holds it leaves exactly the view's `/run` and the socket's own bind.
    let view = ViewSpec::project_only(project)
        .with_tmp(TmpView::PerCommand)
        .granting(Grant::AgentSocket {
            path: PathBuf::from("/run/user/1000/openssh_agent"),
            why: "the operator's agent, forwarded".into(),
        })
        .granting(Grant::ReadOnly {
            path: PathBuf::from("/run/letibot"),
            why: "a card named the directory the socket is in".into(),
        });
    let argv = argv_of(&view, project);
    let under = mounts_under(&argv, Path::new("/run"));
    let mut flags: Vec<&str> = under.iter().map(|(f, _, _)| f.as_str()).collect();
    flags.sort();
    assert_eq!(
        flags,
        vec!["--bind-try", "--tmpfs"],
        "the view's /run and the socket's bind, and nothing else: {}",
        argv.join(" ")
    );
    assert!(
        under.iter().any(|(f, s, d)| f == "--bind-try"
            && d == Path::new(AGENT_SOCKET)
            && s.as_deref().is_some_and(|s| s.ends_with("openssh_agent"))),
        "the socket is still bound where SSH_AUTH_SOCK points: {}",
        argv.join(" ")
    );
}

/// A read grant AT `/tmp` is not bound — the view's own tmpfs replaces that name — so nothing under
/// it is in the view. That includes the host's room files, which `room_files` finds by walking
/// `/tmp/letibot-<uid>/*/room-*`: the grant made `classify` answer `Inside` for their whole subtree,
/// and the mask loop bound `/dev/null` at every one of their names INSIDE the session's own scratch.
/// One mount per room the box has ever run — measured 28 at 18:30 and 52 at 19:38 on a check box,
/// growing with it — and the host's room names, which the mask exists to keep out, appeared
/// in the session as empty files. The count comes from the room's own door
/// (`LETIBOT_ROOM_SHORT_DIR`), so it is the fixture's and never the host's.
#[test]
fn a_read_grant_at_tmp_leaves_the_hosts_room_directories_outside_the_view() {
    // The view's own tmpfs is at `/tmp` by definition, so the fixture lives there too: a grant of
    // that name is what this measures, and a fixture beside it would test nothing.
    let root = Path::new("/tmp").join(format!("letibot-tmp-room-grant-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let data = root.join("data");
    // `room_files` walks the short root's SUBDIRECTORIES, which is how a data dir too deep for
    // `sun_path` keeps its room files at `/tmp/letibot-<uid>/<digest>/room-<host key>.*`.
    let short = root.join("short");
    let room = short.join("0123456789ab");
    for d in [&data, &short, &room] {
        std::fs::create_dir_all(d).expect("a fixture directory");
    }
    let names = ["room-box.sock", "room-box.lease", "room-box.token"];
    for n in &names {
        std::fs::write(room.join(n), "").expect("a room file's name");
    }
    // The project is outside `/tmp`, so nothing but the grant could put a mount under it.
    let project = Path::new("/proj");
    let mut env = letibot_testenv::EnvGuard::lock();
    env.set("XDG_DATA_HOME", &data);
    env.set("LETIBOT_ROOM_SHORT_DIR", &short);
    let view = ViewSpec::project_only(project)
        .with_tmp(TmpView::PerCommand)
        .granting(Grant::ReadOnly {
            path: PathBuf::from("/tmp"),
            why: "a card named the whole temp directory".into(),
        });
    let argv = argv_of(&view, project);
    let joined = argv.join(" ");
    // The fixture as given and as `room_files` also lists it canonically (`/tmp` is a symlink to
    // `/private/tmp` on macOS), so neither spelling slips past the assertion.
    let canon = room.canonicalize().unwrap_or_else(|_| room.clone());
    for dir in [&short, &canon] {
        assert!(
            mounts_under(&argv, dir).is_empty(),
            "the host's room directory {} lands inside the view's `/tmp` because of a grant the \
             argv never mounts: {joined}",
            dir.display()
        );
    }
    for n in &names {
        for base in [&room, &canon] {
            let at = base.join(n).display().to_string();
            assert!(
                !joined.contains(&format!("--ro-bind /dev/null {at}")),
                "the host's room file {at} is named by a mask in the session's scratch: {joined}"
            );
        }
    }
    // And the view's `/tmp` holds exactly its own mount.
    assert_eq!(
        mounts_under(&argv, Path::new("/tmp")).len(),
        1,
        "the view's own --tmpfs and nothing a granted subtree dragged in: {joined}"
    );
    let _ = std::fs::remove_dir_all(&root);
}

/// THE REPORT'S OWN TEST, run for real: a boundary over a view that holds the workspace read-write
/// AND a read grant for the workspace, and a write in the workspace still lands.
///
/// The grant is put in the LIST by hand, because that is the view the report had - a card had
/// already recorded it - and what must survive is the assembly's reading of it. At the base the
/// grants loop emitted `--ro-bind-try <ws> <ws>` after the project's `--bind`, and the command
/// answered `touch: … Read-only file system`.
///
/// `#[cfg(target_os = "linux")]` because bubblewrap is, and the guard names the apparatus it needs
/// rather than passing silently: `LETIBOT_REQUIRE_APPARATUS=1` turns the skip into a failure.
#[cfg(target_os = "linux")]
#[test]
fn a_read_grant_over_the_workspace_still_writes_inside_a_real_boundary() {
    let dir = std::env::temp_dir().join(format!("letibot-grant-write-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let work = dir.join("work");
    std::fs::create_dir_all(&work).expect("a workspace");
    let helper = find_helper().ok();
    let userns = helper.as_deref().is_some_and(bwrap_can_unshare_user);
    let Some(_) = letibot_tokencore::apparatus::present(
        "bwrap and a user namespace to write in",
        helper.is_some() && userns,
    ) else {
        return;
    };
    let helper = helper.expect("a helper");
    let view = ViewSpec {
        grants: vec![Grant::ReadOnly {
            path: work.clone(),
            why: "granted on a card".into(),
        }],
        ..ViewSpec::project_only(&work)
    };
    let mut argv = build_argv(
        &helper,
        &view,
        &Egress::Denied,
        &ConfinePlan {
            cwd: &work,
            env: &[],
        },
    );
    argv.extend([
        "sh".to_string(),
        "-c".to_string(),
        "printf 'built\n' > build.out".to_string(),
    ]);
    let out = std::process::Command::new(&argv[0])
        .args(&argv[1..])
        .current_dir(&dir)
        .output()
        .expect("the helper runs");
    assert!(
        out.status.success(),
        "a write in the workspace was refused inside the boundary: {}{}\n\nargv: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
        argv.join(" ")
    );
    assert!(
        work.join("build.out").exists(),
        "the write did not land: {}",
        argv.join(" ")
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// A read-write grant whose source has GONE, under a read grant that covers it: the release must be a
/// `-try`, or bwrap refuses the whole argv and every later command fails - the failure mode the
/// grants loop's own comment exists to prevent. Measured with the helper, because it is the helper's
/// rule and not this file's.
#[cfg(target_os = "linux")]
#[test]
fn a_gone_writable_root_does_not_refuse_the_argv_it_is_released_in() {
    let dir = std::env::temp_dir().join(format!("letibot-grant-gone-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let work = dir.join("work");
    std::fs::create_dir_all(&work).expect("a workspace");
    let helper = find_helper().ok();
    let userns = helper.as_deref().is_some_and(bwrap_can_unshare_user);
    let Some(_) = letibot_tokencore::apparatus::present(
        "bwrap and a user namespace to run in",
        helper.is_some() && userns,
    ) else {
        return;
    };
    let helper = helper.expect("a helper");
    // A `[boundary] grants_rw` path that was reaped, and a read grant of the directory holding it -
    // which is what makes the assembly release the writable root instead of leaving it read-only.
    let gone = dir.join("gone");
    let view = ViewSpec {
        grants: vec![
            Grant::ReadWrite {
                path: gone.clone(),
                why: "a `grants_rw` entry whose directory was reaped".into(),
            },
            Grant::ReadOnly {
                path: dir.clone(),
                why: "a read card named the directory above it".into(),
            },
        ],
        ..ViewSpec::project_only(&work)
    };
    assert!(!gone.exists(), "the fixture's source is meant to be gone");
    let mut argv = build_argv(
        &helper,
        &view,
        &Egress::Denied,
        &ConfinePlan {
            cwd: &work,
            env: &[],
        },
    );
    argv.extend(["true".to_string()]);
    let out = std::process::Command::new(&argv[0])
        .args(&argv[1..])
        .current_dir(&dir)
        .output()
        .expect("the helper runs");
    assert!(
        out.status.success(),
        "a vanished writable root refused the whole argv: {}{}\n\nargv: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
        argv.join(" ")
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// R750: a room socket is masked by its own DIRECTORY, one empty filesystem, and no bwrap argument
/// names a socket its owner can remove between the listing and the mount. A room file in a
/// directory the view holds something of - the project here - keeps its per-file mask, because
/// emptying that directory would take the command's work with it.
#[test]
fn a_room_sockets_directory_is_one_mount_and_no_room_socket_is_named() {
    let dir = std::env::temp_dir().join(format!("letibot-room-dir-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let project = dir.join("project");
    let home = dir.join("home");
    let data = dir.join("data");
    let room = dir.join("room");
    for d in [&project, &home, &data, &room] {
        std::fs::create_dir_all(d).expect("a fixture directory");
    }
    let sock = room.join("room.sock");
    std::fs::write(&sock, "").expect("the socket's name");
    let mut env = letibot_testenv::EnvGuard::lock();
    env.set("XDG_DATA_HOME", &data);
    env.set("LETIBOT_ROOM_SOCKET", &sock);
    let view = ViewSpec::project_only(&project)
        .with_home(HomeView::Dir(home))
        .wide();
    let joined = argv_of(&view, &project).join(" ");
    assert!(
        joined.contains(&format!("--tmpfs {}", room.display())),
        "the room's own directory is one empty filesystem: {joined}"
    );
    assert!(
        !joined.contains(&format!("--ro-bind /dev/null {}", sock.display())),
        "the socket is named by a mask, and its owner can remove it before the mount: {joined}"
    );
    // A room file inside the project: the project is the view's own, so it keeps the per-file mask.
    let inside = project.join("room.sock");
    std::fs::write(&inside, "").expect("a room name in the project");
    env.set("LETIBOT_ROOM_SOCKET", &inside);
    let joined = argv_of(&view, &project).join(" ");
    assert!(
        joined.contains(&format!("--ro-bind /dev/null {}", inside.display())),
        "a room file in the project keeps its mask: {joined}"
    );
    assert!(
        !joined.contains(&format!("--tmpfs {}", project.display())),
        "the project is not emptied for it: {joined}"
    );
    // A socket directly in the temp directory's root: a shared directory is never emptied.
    if std::env::temp_dir() == Path::new("/tmp") {
        let shared =
            Path::new("/tmp").join(format!("letibot-room-shared-{}.sock", std::process::id()));
        std::fs::write(&shared, "").expect("a room name in the temp root");
        env.set("LETIBOT_ROOM_SOCKET", &shared);
        let joined = argv_of(&view, &project).join(" ");
        assert!(
            joined.contains(&format!("--ro-bind /dev/null {}", shared.display())),
            "a room socket in /tmp keeps its mask: {joined}"
        );
        assert!(
            !joined.contains("--tmpfs /tmp "),
            "the temp directory's root is not emptied: {joined}"
        );
        let _ = std::fs::remove_file(&shared);
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// R750's acceptance, measured with the helper: the coordinator stops - removing its socket -
/// between the listing that built the argv and the mount that would have masked it. The session
/// must still open, and bwrap must leave nothing at the socket's path in the operator's tree.
#[cfg(target_os = "linux")]
#[test]
fn a_room_socket_removed_after_the_listing_costs_the_start_nothing() {
    let dir = std::env::temp_dir().join(format!("letibot-room-gone-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let project = dir.join("project");
    let home = dir.join("home");
    let data = dir.join("data");
    let room = dir.join("room");
    for d in [&project, &home, &data, &room] {
        std::fs::create_dir_all(d).expect("a fixture directory");
    }
    let helper = find_helper().ok();
    let userns = helper.as_deref().is_some_and(bwrap_can_unshare_user);
    let Some(_) = letibot_tokencore::apparatus::present(
        "bwrap and a user namespace to open a session in",
        helper.is_some() && userns,
    ) else {
        return;
    };
    let helper = helper.expect("a helper");
    let sock = room.join("room.sock");
    let listener = std::os::unix::net::UnixListener::bind(&sock).expect("a bound room socket");
    let mut env = letibot_testenv::EnvGuard::lock();
    env.set("XDG_DATA_HOME", &data);
    env.set("LETIBOT_ROOM_SOCKET", &sock);
    let view = ViewSpec::project_only(&project)
        .with_home(HomeView::Dir(home))
        .wide();
    let mut argv = build_argv(
        &helper,
        &view,
        &Egress::Denied,
        &ConfinePlan {
            cwd: &project,
            env: &[],
        },
    );
    // The coordinator stops: the socket is gone before bwrap mounts anything.
    drop(listener);
    std::fs::remove_file(&sock).expect("the socket is removed");
    argv.extend(["true".to_string()]);
    let out = std::process::Command::new(&argv[0])
        .args(&argv[1..])
        .current_dir(&dir)
        .output()
        .expect("the helper runs");
    assert!(
        out.status.success(),
        "a room socket gone between the listing and the mount refused the session: {}{}\n\nargv: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
        argv.join(" ")
    );
    assert!(
        !sock.exists(),
        "bwrap made the mask's mount point in the operator's tree: {}\n\nargv: {}",
        sock.display(),
        argv.join(" ")
    );
    assert!(
        room.is_dir(),
        "the room's own directory stays: {}",
        room.display()
    );
    let _ = std::fs::remove_dir_all(&dir);
}
