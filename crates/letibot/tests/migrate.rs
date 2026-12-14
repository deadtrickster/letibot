//! `letibot --migrate` end to end, with a fake ssh and two fake remotes.
//! Proves orchestration and every byte that crosses. Not proved: a real `ssh -L`, a real remote
//! build, a head attached through the forward.

use std::path::{Path, PathBuf};
use std::process::Output;

use letibot_sessionlog::SessionEvent;
use letibot_sessionlog::activity::{Activity, Waiting};
use letibot_sessionlog::registry::{Registry, SessionWiring};
use letibot_sessionlog::server::serve_registry_rooted;
use letibot_sessionlog::testing::FOREIGN_TREE;
use letibot_tokencore::store::{SessionRecord, StablePrefixRecord, Store};
use letibot_transcript::TranscriptItem;

const SESSION: &str = "s-1789919514688401228";
/// The last eight characters of [`SESSION`] - the branch and worktree suffix.
const SHORT: &str = "88401228";

/// One throwaway world: a laptop, two hosts, a store, a checkout and a fake ssh.
struct Fixture {
    root: PathBuf,
    home: PathBuf,
    store: PathBuf,
    checkout: PathBuf,
    hosts: PathBuf,
    ssh: PathBuf,
    ssh_log: PathBuf,
    remotes: PathBuf,
    run: PathBuf,
    src: PathBuf,
    /// Whether this box's own store is a SPLIT set (`shared.db` + `projects/<key>.db`) rather than
    /// one `sessions.db`. Every box an operator runs today is the first, and a transfer out of it
    /// carries `session.project` - a column a single-file store has never had, which is what made
    /// arangodb1 refuse a move from mac1 (mac1 #4664).
    split_store: bool,
}

impl Fixture {
    fn new(name: &str) -> Fixture {
        Fixture::build(name, false, false)
    }

    /// The same world with a workspace that is a PLAIN FOLDER rather than a checkout: the shape of
    /// the operator's 3.1 GB planner folder, which has no repository in it and so cannot go as a
    /// branch. `--tree rsync` and `--tree there` are about this fixture.
    fn plain(name: &str) -> Fixture {
        Fixture::build(name, true, false)
    }

    /// The same world with the laptop's store SPLIT, which is what mac1's and lab2x1's stores are:
    /// the session's row is in `shared.db`, its history in `projects/<key>.db`, and the transfer
    /// that leaves carries the `project` column with it.
    fn split(name: &str) -> Fixture {
        Fixture::build(name, false, true)
    }

    fn build(name: &str, plain: bool, split_store: bool) -> Fixture {
        let root = std::env::temp_dir().join("letibot-rh4-tests").join(format!(
            "{name}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let run = Fixture::short_run(name);
        let _ = std::fs::remove_dir_all(&run);
        for dir in ["home", "bin", "tmp"] {
            std::fs::create_dir_all(root.join(dir)).expect("the fixture's dirs");
        }
        std::fs::create_dir_all(&run).expect("the fixture's runtime dir");
        let mut f = Fixture {
            home: root.join("home"),
            // A split store is named by its DATA DIRECTORY; an unsplit one by its single file.
            store: if split_store {
                root.join("store")
            } else {
                root.join("store/sessions.db")
            },
            checkout: root.join("home/checkout"),
            hosts: root.join("hosts.toml"),
            ssh: root.join("bin/ssh"),
            ssh_log: root.join("ssh.log"),
            remotes: root.join("remotes"),
            run,
            src: root.join("fake-letibot-src"),
            root,
            split_store,
        };
        std::fs::create_dir_all(f.store.parent().unwrap()).unwrap();
        f.write_hosts();
        f.write_fake_ssh();
        f.make_fake_source();
        if plain {
            f.make_plain_folder();
        } else {
            f.make_checkout();
        }
        f.make_remotes();
        // Resolved LAST, because a Mac's `/var` is a symlink to `/private/var` and the host's
        // side answers `pwd -P`: two spellings of one directory would fail every comparison.
        // After this, `seed_store` writes the resolved checkout, which is what the move reads.
        for dir in [&mut f.home, &mut f.checkout, &mut f.remotes] {
            *dir = std::fs::canonicalize(&*dir).unwrap_or_else(|_| dir.clone());
        }
        f.seed_store();
        f
    }

    fn write_hosts(&self) {
        // `mise = false`, because these hosts are fakes on this box: the default would find
        // the real `mise` behind the fake ssh and wrap every command in `mise exec`.
        std::fs::write(
            &self.hosts,
            "[host.lab2x1]\nhostname = \"lab2x1\"\nuser = \"dead\"\nroot = \"~/letibot-remote\"\n\
             mise = false\n\
             \n[host.lubuntu1]\nhostname = \"lubuntu1\"\nuser = \"dead\"\n\
             root = \"~/letibot-remote\"\nmise = false\n",
        )
        .unwrap();
        // The two facts a connection is refused without, both letibot's own: a dedicated key
        // per host and the host key accepted in letibot's known-hosts file.
        let paths = letibot_tools::remote::Paths::in_home(&self.home);
        std::fs::create_dir_all(paths.keys()).unwrap();
        let mut known = String::new();
        for host in ["lab2x1", "lubuntu1"] {
            std::fs::write(paths.default_key(host), format!("the {host} key")).unwrap();
            known.push_str(&format!(
                "{host} ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAI{host}\n"
            ));
        }
        std::fs::write(paths.known_hosts(), known).unwrap();
    }

    /// The fake ssh: skip ssh's own options, then run the command against the home the target
    /// names. A forward (`-N`) is recorded and exits - there is nothing to forward to here.
    fn write_fake_ssh(&self) {
        self.write_fake_ssh_with("");
    }

    /// The same fake, with a prelude - how a test makes a host misbehave. `prelude` runs before
    /// the command is dispatched, so a `sleep 300` there is a host that has stopped answering and an
    /// `exit 255` is one whose connection went away.
    ///
    /// The remote command is `"$*"`, joined - which is what real ssh does with it, and the shape a
    /// multi-word one needs (`rsync --server -logDtpr… . /path`). And `-l` is skipped as an option
    /// WITH its argument, because rsync names the login that way rather than as `user@host`: without
    /// it the fake takes `dead` for the target and hands `lab2x1 rsync --server …` to a shell.
    fn write_fake_ssh_with(&self, prelude: &str) {
        // `[ $# -eq 0 ] && exit 0` first: `write_stub`'s probe runs this with no arguments, and
        // the prelude is how a test makes a host misbehave - a `sleep 300` run by the probe would
        // be this fixture hanging before any test began.
        let body = format!(
            "#!/bin/sh\n\
             [ $# -eq 0 ] && exit 0\n\
             printf '%s\\n' \"$*\" >> \"$LETIBOT_FAKE_SSH_LOG\"\n\
                 case \" $* \" in *\" -N \"*) exit 0 ;; esac\n\
                 while [ $# -gt 0 ]; do\n\
                   case \"$1\" in\n\
                     -i|-o|-L|-F|-l) shift 2 ;;\n\
                     -*) shift ;;\n\
                     *) break ;;\n\
                   esac\n\
                 done\n\
                 {prelude}\
\
                 target=\"$1\"; shift\n\
                 cmd=\"$*\"\n\
                 HOME=\"$LETIBOT_FAKE_REMOTES/${{target#*@}}\"\n\
                 export HOME\n\
                 mkdir -p \"$HOME/bin\"\n\
                 PATH=\"$HOME/bin:$PATH\"\n\
                 export PATH\n\
                 exec sh -c \"$cmd\"\n"
        );
        letibot_tools::testing::write_stub(&self.ssh, &body);
    }

    /// The tree a host is built from: a tiny checkout, because the real one is 226 MB of history
    /// that this test has no business bundling to prove an argv is right.
    fn make_fake_source(&self) {
        std::fs::create_dir_all(self.src.join("crates/harnessd")).unwrap();
        std::fs::write(self.src.join("Cargo.toml"), "[workspace]\n").unwrap();
        git(&self.src, &["init", "-q"]);
        letibot_tools::testing::repo_config(&self.src);
        git(&self.src, &["add", "-A"]);
        git(&self.src, &["commit", "-q", "-m", "a tree to build"]);
    }

    /// The session's checkout: one commit, one uncommitted file - the file is what proves the
    /// move LISTS what it does not carry.
    fn make_checkout(&self) {
        std::fs::create_dir_all(&self.checkout).unwrap();
        std::fs::write(self.checkout.join("Cargo.toml"), "[workspace]\n").unwrap();
        git(&self.checkout, &["init", "-q"]);
        letibot_tools::testing::repo_config(&self.checkout);
        git(&self.checkout, &["add", "-A"]);
        git(
            &self.checkout,
            &["commit", "-q", "-m", "the session's tree"],
        );
        std::fs::write(self.checkout.join("uncommitted.txt"), "left behind\n").unwrap();
    }

    /// A workspace that is a folder, not a repository: files that must travel, a build directory
    /// that must not, and a `.letibotignore` naming one more thing to leave out.
    fn make_plain_folder(&self) {
        std::fs::create_dir_all(self.checkout.join("target")).unwrap();
        std::fs::create_dir_all(self.checkout.join("scratch")).unwrap();
        std::fs::create_dir_all(self.checkout.join("data")).unwrap();
        std::fs::write(self.checkout.join("plan.md"), "# the plan\n").unwrap();
        std::fs::write(self.checkout.join("data/notes.txt"), "notes\n").unwrap();
        std::fs::write(
            self.checkout.join("target/build.o"),
            "an object file that must not travel\n",
        )
        .unwrap();
        std::fs::write(
            self.checkout.join("scratch/big.bin"),
            "scratch, also not wanted\n",
        )
        .unwrap();
        std::fs::write(
            self.checkout.join(".letibotignore"),
            "# what a copy leaves out\nscratch/\n",
        )
        .unwrap();
    }

    /// A session with three rows, a todo, a job and a mode - enough that a table the transfer
    /// forgot would be missed by the assertions below.
    fn seed_store(&self) {
        let store = if self.split_store {
            Store::open_set(&self.store, &self.local_key()).expect("a split set")
        } else {
            Store::open(&self.store).unwrap()
        };
        let tokens = vec![1u32, 2, 3, 4];
        let prefix = StablePrefixRecord {
            dialect_sha: "aa".repeat(32),
            system: "you are a harness".into(),
            tools_json: vec![r#"{"name":"read"}"#.into()],
            h_init: letibot_tokencore::ledger::hash_tokens(&tokens),
            tokens: tokens.clone(),
            vocab_source: "/models/x.gguf".into(),
            effort: None,
        };
        let prefix_id = store.put_stable_prefix(&prefix).unwrap();
        store
            .put_session(&SessionRecord {
                id: SESSION.into(),
                title: Some("the one that moves".into()),
                model_id: "qwen-3.8-27b".into(),
                dialect_sha: prefix.dialect_sha.clone(),
                workspace_root: self.checkout.display().to_string(),
                owner: "dead".into(),
                role: Some("leticode".into()),
                approvers: vec!["dead".into()],
                parent_session_id: None,
            })
            .unwrap();
        store.put_transcript("tr-1", SESSION, &prefix_id).unwrap();
        let mut ledger = letibot_tokencore::ledger::TokenLedger::new("tr-1", &tokens).unwrap();
        let items: Vec<(TranscriptItem, Vec<u32>)> = vec![
            (
                TranscriptItem::System {
                    text: "boot".into(),
                    origin: letibot_transcript::SystemOrigin::Bootstrap,
                },
                vec![20, 21],
            ),
            (
                TranscriptItem::User {
                    speaker: Default::default(),
                    parts: vec![letibot_transcript::UserPart::Text {
                        text: "move me".into(),
                    }],
                },
                vec![22],
            ),
            (
                TranscriptItem::Assistant {
                    text: "on it".into(),
                    tool_calls: vec![],
                    truncated: false,
                },
                vec![23, 24],
            ),
        ];
        for (seq, (item, toks)) in items.iter().enumerate() {
            let row = ledger.append(&format!("it-{seq}"), toks).unwrap().clone();
            store
                .append_item("tr-1", seq as u32, item, &row, toks)
                .unwrap();
        }
        store
            .set_session_mode(SESSION, "writes-allowed", None)
            .unwrap();
    }

    /// The two hosts: a home each, and the `cargo` a move would find there. The fake cargo
    /// writes a `letibot-multi` that IS this build - so the far side's export/import/mark are real code -
    /// and a `harnessd` that records its argv and exits, because no test starts a daemon.
    fn make_remotes(&self) {
        for name in ["lab2x1", "lubuntu1"] {
            let home = self.remotes.join(name);
            std::fs::create_dir_all(home.join("bin")).unwrap();
            std::fs::create_dir_all(home.join(".config/letibot")).unwrap();
            // The host has its own keys - a move refuses without them, and that refusal has
            // its own case below.
            std::fs::write(
                home.join(".config/letibot/providers.toml"),
                "[deepseek]\nkey = \"the host's own\"\n",
            )
            .unwrap();
            let cargo = home.join("bin/cargo");
            // `[ $# -eq 0 ] && exit 0`: the probe runs this with no arguments, and a probe that
            // logged a cargo line and rewrote the fake `letibot-multi` would leave its own marks in a
            // fixture that asserts on what the move did.
            letibot_tools::testing::write_stub(
                &cargo,
                &format!(
                    "#!/bin/sh\n\
                     [ $# -eq 0 ] && exit 0\n\
                     printf 'cargo %s\\n' \"$*\" >> \"$LETIBOT_FAKE_SSH_LOG\"\n\
                     mkdir -p target/release\n\
                     printf '#!/bin/sh\\ncase \"$(basename \"$0\")\" in\\n  harnessd) printf \
                     \"harnessd %s\\\\n\" \"$*\" >> \"$LETIBOT_FAKE_SSH_LOG\"; exit 0 ;;\\nesac\\n\
                     exec \"{}\" \"$@\"\\n' \"$LETIBOT_REAL_LETIBOT\" > target/release/letibot-multi\n\
                     chmod +x target/release/letibot-multi\n",
                    env!("CARGO_BIN_EXE_letibot-multi")
                ),
            );
        }
    }

    /// A fleet deploy on a fake host: `~/.local/bin/harnessd` answering `--version` with
    /// `answer`, and the `letibot-multi` beside it that answers the far verbs. This is the
    /// directory `install.sh` puts binaries in, so it is what a host that has ever been
    /// deployed to has - and what the move looks for before it reaches for a compiler.
    fn install_harnessd(&self, host: &str, answer: &str) {
        let dir = self.remotes.join(host).join(".local/bin");
        std::fs::create_dir_all(&dir).unwrap();
        letibot_tools::testing::write_stub(
            &dir.join("harnessd"),
            &format!("#!/bin/sh\n[ $# -eq 0 ] && exit 0\nprintf '%s\\n' \"{answer}\"\n"),
        );
        // The far verbs are answered by `letibot-multi` and not by `harnessd`, so a deploy has
        // both, and the real binary stands in for the one `install.sh` copied there.
        letibot_tools::testing::write_stub(
            &dir.join("letibot-multi"),
            &format!(
                "#!/bin/sh\n[ $# -eq 0 ] && exit 0\nexec \"{}\" \"$@\"\n",
                env!("CARGO_BIN_EXE_letibot-multi")
            ),
        );
    }

    /// The environment a migration subprocess runs in: this world and nothing of the operator's.
    fn env(&self) -> Vec<(String, String)> {
        let real = env!("CARGO_BIN_EXE_letibot-multi");
        vec![
            ("HOME".into(), self.home.display().to_string()),
            // Keys and known hosts are read from here before `$HOME/.config`, so an outer one would win.
            (
                "XDG_CONFIG_HOME".into(),
                self.home.join(".config").display().to_string(),
            ),
            ("XDG_RUNTIME_DIR".into(), self.run.display().to_string()),
            ("TMPDIR".into(), self.root.join("tmp").display().to_string()),
            // EMPTY, which is how both readings say unset: `letibot_paths::absolute` drops a
            // relative value and the far probe's `${XDG_DATA_HOME:-…}` an empty one. An outer one
            // would send the host's data directory - and so every destination store - outside this
            // world, because the fake ssh hands the child this process's environment.
            ("XDG_DATA_HOME".into(), String::new()),
            // The store door ABORTS a debug binary that opens its own default data directory
            // (`letibot_paths::refuse_the_default_store`) — a guard against a test writing the
            // operator's rows. A moved session's store on a host IS that host's default data
            // directory, which is the whole point of `--migrate`, so the far side of these moves
            // opens it by design. `0` is that guard's own escape hatch, and it is safe here for one
            // reason: every path this world can name is inside `root` — `HOME` is the fixture's, and
            // `XDG_DATA_HOME` above is empty, so no operator store is reachable from a child.
            ("LETIBOT_REFUSE_DEFAULT_STORE".into(), "0".into()),
            ("LETIBOT_STORE".into(), self.store.display().to_string()),
            ("LETIBOT_HOSTS".into(), self.hosts.display().to_string()),
            ("LETIBOT_SSH".into(), self.ssh.display().to_string()),
            ("LETIBOT_SRC".into(), self.src.display().to_string()),
            (
                "LETIBOT_FAKE_SSH_LOG".into(),
                self.ssh_log.display().to_string(),
            ),
            (
                "LETIBOT_FAKE_REMOTES".into(),
                self.remotes.display().to_string(),
            ),
            ("LETIBOT_REAL_LETIBOT".into(), real.to_string()),
        ]
    }

    /// The runtime dir has to be SHORT: a unix socket path is bounded by `SUN_LEN` (104 here),
    /// and `/var/folders/…` plus `letibot/migrated-<36 chars>.sock` is past it. The bind then
    /// fails with `path must be shorter than SUN_LEN`, which reads like a launcher bug.
    fn short_run(name: &str) -> PathBuf {
        PathBuf::from("/tmp").join(format!("rh4-{}-{name}", std::process::id()))
    }

    fn migrate(&self, args: &[&str]) -> Output {
        let mut cmd = letibot_testenv::command(env!("CARGO_BIN_EXE_letibot-multi"));
        cmd.arg("--migrate").args(args);
        for (k, v) in self.env() {
            cmd.env(k, v);
        }
        cmd.output().expect("the migration verb ran")
    }

    /// The same verb with NO tree to build from - the laptop with an installed `letibot` and no
    /// checkout, which is the case that must not be refused when the host already runs this build.
    /// An empty `$LETIBOT_SRC` is how the fixture says "none": the test binary itself sits under a
    /// target dir that could otherwise be walked up into a checkout, and an empty variable is what
    /// a shell means by unsetting one.
    fn migrate_without_src(&self, args: &[&str]) -> Output {
        let mut cmd = letibot_testenv::command(env!("CARGO_BIN_EXE_letibot-multi"));
        cmd.arg("--migrate").args(args);
        for (k, v) in self.env() {
            if k != "LETIBOT_SRC" {
                cmd.env(k, v);
            }
        }
        cmd.env("LETIBOT_SRC", "");
        cmd.output().expect("the migration verb ran")
    }

    fn ssh_log(&self) -> String {
        std::fs::read_to_string(&self.ssh_log).unwrap_or_default()
    }

    fn record(&self) -> PathBuf {
        self.run
            .join("letibot")
            .join(format!("migrated-{SESSION}.json"))
    }

    /// This box's own store, opened the way its shape says: a set for a split box, one file for
    /// an unsplit one.
    fn local_store(&self) -> Store {
        if self.split_store {
            Store::open_set_existing(&self.store, &self.local_key()).expect("this box's set")
        } else {
            Store::open(&self.store).unwrap()
        }
    }

    /// The project file this box's own session is filed under.
    fn local_key(&self) -> String {
        project_key(&self.checkout.display().to_string())
    }

    /// Where a host's OWN store is: that box's data directory - the store its daemons, its
    /// launcher and its `letibot --session ID` all read. Not a file inside the migration root:
    /// a daemon started against the split set cannot see one, which is what made a moved session
    /// unopenable on the box it had just been moved to (mac1 #4664, arangodb1).
    fn remote_data(&self, host: &str) -> PathBuf {
        self.remotes.join(host).join(".local/share/letibot")
    }

    /// Where a git move checks the workspace out on a host: `<root>/checkout/<short>`.
    fn remote_checkout(&self, host: &str) -> PathBuf {
        self.remotes
            .join(host)
            .join("letibot-remote/checkout")
            .join(SHORT)
    }

    /// The host's store as the set it is, for the project a workspace hashes to.
    fn remote_store_at(&self, host: &str, workspace: &Path) -> Store {
        let dir = self.remote_data(host);
        Store::open_set_existing(&dir, &project_key(&workspace.display().to_string()))
            .unwrap_or_else(|e| panic!("{} on `{host}`: {e}", dir.display()))
    }

    /// The host's store for the checkout the move put in the migration root.
    fn remote_store(&self, host: &str) -> Store {
        let ws = self.remote_checkout(host);
        self.remote_store_at(host, &ws)
    }

    /// The single file inside the migration root that an OLDER `letibot --migrate` wrote. Reads
    /// still look there, so a session parked by that build can come home; nothing is written to it.
    fn remote_legacy_store(&self, host: &str) -> PathBuf {
        self.remotes
            .join(host)
            .join("letibot-remote/.letibot/sessions.db")
    }

    /// A session an older build left on a host: its rows are in the single file inside the
    /// migration root, this box's row names that host, and the host's own data directory holds
    /// nothing of it. Exactly the shape `--to arangodb1` wrote before the store moved.
    fn park_on_host(&self, host: &str) {
        let here = self.local_store();
        let transfer = here.export_session(SESSION).expect("the session exports");
        let legacy = self.remote_legacy_store(host);
        std::fs::create_dir_all(legacy.parent().unwrap()).unwrap();
        let there = Store::open(&legacy).expect("the host's legacy store");
        there
            .import_session(
                &transfer,
                &letibot_tokencore::store::ImportInto {
                    workspace: self.remote_checkout(host).display().to_string(),
                },
            )
            .expect("the parked copy");
        here.set_lives_on(SESSION, Some(host)).expect("the marker");
    }

    fn local_lives_on(&self) -> Option<String> {
        self.local_store()
            .lives_on(SESSION)
            .unwrap()
            .map(|(on, _)| on)
    }

    fn remote_lives_on(&self, host: &str) -> Option<Option<String>> {
        if !self.remote_data(host).join("shared.db").is_file() {
            return None;
        }
        Some(
            self.remote_store(host)
                .lives_on(SESSION)
                .unwrap()
                .map(|(on, _)| on),
        )
    }
}

/// The project key a workspace's rows are filed under: the same hash the store's own split uses.
fn project_key(workspace: &str) -> String {
    letibot_tokencore::migrate_split::project_key(workspace)
}

/// The launcher's key: the first twelve hex of the workspace's SHA-256, with nothing added.
fn key12(path: &Path) -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(path.as_os_str().as_encoded_bytes());
    format!(
        "{:.12}",
        h.finalize()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    )
}

fn git(dir: &Path, args: &[&str]) {
    let out = letibot_tools::testing::git(dir)
        .args(args)
        .output()
        .expect("git ran");
    assert!(
        out.status.success(),
        "git {args:?} in {}: {}",
        dir.display(),
        String::from_utf8_lossy(&out.stderr)
    );
}

fn git_out(dir: &Path, args: &[&str]) -> String {
    let out = letibot_tools::testing::git(dir)
        .args(args)
        .output()
        .expect("git ran");
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn said(out: &Output) -> String {
    format!(
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

// ---------------------------------------------------------------------------------------------
// The tests
// ---------------------------------------------------------------------------------------------

/// Laptop → host. The rows, the tree, the daemon's argv, the forward and both markers.
#[test]
fn a_move_to_a_host_carries_the_rows_the_tree_and_the_socket() {
    let f = Fixture::new("to-host");
    let out = f.migrate(&[SESSION, "--to", "lab2x1"]);
    let text = said(&out);
    assert!(out.status.success(), "the move failed: {text}");
    assert!(
        text.contains("uncommitted change(s) are NOT carried"),
        "the person has to be told what stayed behind: {text}"
    );
    assert!(text.contains("uncommitted.txt"), "{text}");

    // The rows are in the host's own store, and the host's row is the live one.
    assert_eq!(
        f.remote_lives_on("lab2x1"),
        Some(None),
        "the copy on the host is live: {text}"
    );
    let there = f.remote_store("lab2x1");
    let row = there.session(SESSION).unwrap().expect("the row moved");
    assert_eq!(
        row.workspace_root,
        f.remote_checkout("lab2x1").display().to_string(),
        "the workspace is the host's checkout, not the laptop's"
    );
    assert_eq!(row.title.as_deref(), Some("the one that moves"));
    assert_eq!(
        there.session_mode(SESSION).unwrap().map(|(m, _)| m),
        Some("writes-allowed".into()),
        "the mode is the session's and it travels"
    );
    assert_eq!(there.load_transcript("tr-1").unwrap().items.len(), 3);

    // The tree is a checkout on `remote/<short>`, with the same HEAD.
    let wt = f.remote_checkout("lab2x1");
    assert!(wt.is_dir(), "the checkout landed at {}", wt.display());
    assert_eq!(
        git_out(&wt, &["rev-parse", "HEAD"]),
        git_out(&f.checkout, &["rev-parse", "HEAD"])
    );
    assert_eq!(
        git_out(&wt, &["rev-parse", "--abbrev-ref", "HEAD"]),
        format!("remote/{SHORT}")
    );

    // The laptop's copy is marked, and is NOT deleted.
    assert_eq!(f.local_lives_on().as_deref(), Some("lab2x1"));
    assert!(
        f.local_store().session(SESSION).unwrap().is_some(),
        "the rows stay: a move back has something to come back to"
    );

    // The record a head reads, and the ssh argv that made it.
    let record = f.record();
    assert!(record.is_file(), "no record at {}", record.display());
    let body = std::fs::read_to_string(&record).unwrap();
    assert!(body.contains("\"host\": \"lab2x1\""), "{body}");
    assert!(body.contains(&format!("migrated-{SESSION}.sock")), "{body}");
    let log = f.ssh_log();
    for needle in [
        "cargo build --release --offline -p letibot",
        "-N",
        "-L",
        "--session",
        "--no-queue",
        "base64",
    ] {
        assert!(
            log.contains(needle),
            "the move never ran `{needle}` over ssh:\n{log}"
        );
    }
    // And the ssh options the doc names, on every call that carried one.
    assert!(
        log.contains("BatchMode=yes") && log.contains("IdentitiesOnly=yes"),
        "a host that asks for a password must be refused by ssh, not prompted:\n{log}"
    );
    assert!(log.contains("ControlMaster=auto"), "{log}");
}

/// The daemon a move starts on the host carries the SEAT the source recorded: the point from the
/// session's own row, and the shell and its read-only grants from the record `scripts/letibot` left
/// beside its socket. Started without them the moved session had no `bash` and no `monitor` - `harnessd`
/// defaults to no shell - and it opened at the destination's default point, because a box has no
/// mode row for a folder it has just been handed. That is the report from arangodb1 (#4700).
#[test]
fn the_daemon_a_move_starts_carries_the_seat_the_source_recorded() {
    let f = Fixture::new("seat");
    // The launcher's record for the folder's daemon: it was started with a shell and the toolchain
    // grant, and one grant the destination will not have.
    let rundir = f.run.join("letibot");
    std::fs::create_dir_all(&rundir).unwrap();
    let cargo = f.home.join(".cargo");
    std::fs::create_dir_all(&cargo).unwrap();
    std::fs::write(
        rundir.join(format!("{}.json", key12(&f.checkout))),
        format!(
            r#"{{"workspace": "{}", "socket": "/r/s.sock", "pid": 4242, "bash": true,
                 "grants": ["{}", "{}"]}}"#,
            f.checkout.display(),
            cargo.display(),
            f.home.join(".rustup-absent-here").display(),
        ),
    )
    .unwrap();

    let out = f.migrate(&[SESSION, "--to", "lab2x1"]);
    let text = said(&out);
    assert!(out.status.success(), "the move failed: {text}");

    // The script travels inside `bash -lc '...'`, so every quote in it is doubled. Put them back
    // once: what is left is the shell the host was handed, and these assertions are about that.
    let log = f.ssh_log().replace("'\\''", "'");
    let started = log
        .lines()
        .find(|line| line.contains("/harnessd --workspace"))
        .expect("a daemon started over ssh");
    assert!(
        started.contains("--mode 'writes allowed'"),
        "the point the source recorded (its row says `writes-allowed`) is not on the daemon: {started}"
    );
    assert!(
        started.contains("--bash"),
        "the shell the source's daemon was started with is not on this one: {started}"
    );
    // A grant is handed only where the box has the directory, so it goes in behind a test for it -
    // the launcher's own rule, and a daemon that will not start over a missing path is worse.
    assert!(
        log.contains(&format!(
            "if [ -e '{}' ]; then set -- \"$@\" --grant-ro '{}'; fi",
            cargo.display(),
            cargo.display()
        )),
        "the grant the box has is not carried behind its existence check:\n{log}"
    );
    assert!(
        !started.contains(".rustup-absent-here"),
        "a grant for a directory that is not there would stop the daemon from starting: {started}"
    );

    // The output says what was carried and where each answer was read from.
    assert!(text.contains("its seat:"), "{text}");
    assert!(text.contains("`writes allowed`"), "{text}");
    assert!(text.contains("daemon record"), "{text}");

    // And the record a head lists on this box tells the truth about the session's seat: it used to
    // carry `"bash": false` whatever the daemon on the host had been started with.
    let body = std::fs::read_to_string(f.record()).unwrap();
    assert!(body.contains("\"bash\": true"), "{body}");
    assert!(body.contains("\"mode\": \"writes allowed\""), "{body}");
    assert!(body.contains("leticode"), "the role is the row's: {body}");
}

/// A host that ALREADY runs this build - the fleet deploy in `~/.local/bin` - is not given a
/// second one: nothing is compiled, and the daemon that starts is the installed binary.
#[test]
fn a_host_with_this_build_installed_runs_the_session_on_it_and_nothing_is_built() {
    let f = Fixture::new("installed-harnessd");
    let commit = git_out(&f.src, &["rev-parse", "HEAD"]);
    f.install_harnessd(
        "lab2x1",
        &format!("harnessd {} {commit}", env!("CARGO_PKG_VERSION")),
    );

    let out = f.migrate(&[SESSION, "--to", "lab2x1"]);
    let text = said(&out);
    assert!(out.status.success(), "the move failed: {text}");
    assert!(
        text.contains("using the host's installed harnessd"),
        "{text}"
    );

    let log = f.ssh_log();
    assert!(
        !log.contains("cargo build"),
        "a host with this build was compiled on:\n{log}"
    );
    assert!(
        !log.contains("source.bundle"),
        "no tree was shipped to a host that has it:\n{log}"
    );
    // The daemon's own line, found by what it runs rather than by its spelling: the directory in it
    // is quoted by `sh_quote`, so a literal path needle would be a test of the quoting layer.
    let started = log
        .lines()
        .find(|line| line.contains("harnessd --workspace"))
        .expect("a daemon started over ssh");
    assert!(
        started.contains("/.local/bin") && !started.contains("/.letibot/bin"),
        "the daemon that started is the installed one, not a build the move made:\n{started}"
    );
    // The far verbs (`--mark` is one of them) are answered by `letibot-multi`, and they run from
    // the same install - a different code path from the daemon start, and the one the rows go by.
    let marked = log
        .lines()
        .find(|line| line.contains("--mark"))
        .expect("the marker is written by the host's own binary");
    assert!(
        marked.contains("/.local/bin/letibot-multi"),
        "the far verbs run from the install too:\n{marked}"
    );
    // And it is still a move: the rows went, the marker is set, the branch is there.
    assert_eq!(f.remote_lives_on("lab2x1"), Some(None), "{text}");
    assert_eq!(f.local_lives_on().as_deref(), Some("lab2x1"));
    assert!(f.remote_checkout("lab2x1").is_dir(), "{text}");
}

/// The install from ANOTHER commit - the fleet is a build behind, or the tree moved - is not this
/// build. The reason is said, naming both commits, and the tree is built there as it always was.
#[test]
fn an_installed_harnessd_from_another_commit_is_not_used_and_the_reason_is_said() {
    let f = Fixture::new("installed-other-commit");
    let there = "0123456789abcdef0123456789abcdef01234567";
    f.install_harnessd(
        "lab2x1",
        &format!("harnessd {} {there}", env!("CARGO_PKG_VERSION")),
    );

    let out = f.migrate(&[SESSION, "--to", "lab2x1"]);
    let text = said(&out);
    assert!(out.status.success(), "the move failed: {text}");
    assert!(
        text.contains("0123456789ab")
            && text.contains(&git_out(&f.src, &["rev-parse", "HEAD"])[..12]),
        "both commits are named, short: {text}"
    );
    assert!(text.contains("building this tree there"), "{text}");
    assert!(
        f.ssh_log()
            .contains("cargo build --release --offline -p letibot"),
        "{}",
        f.ssh_log()
    );
}

/// Every install from BEFORE this row printed two words and no commit. It cannot be proved to be
/// this build, and a daemon of a different build writing the session's rows is the failure this
/// whole check exists to avoid - so the tree is built there.
#[test]
fn an_installed_harnessd_that_names_no_commit_is_not_used() {
    let f = Fixture::new("installed-no-commit");
    f.install_harnessd("lab2x1", &format!("harnessd {}", env!("CARGO_PKG_VERSION")));

    let out = f.migrate(&[SESSION, "--to", "lab2x1"]);
    let text = said(&out);
    assert!(out.status.success(), "the move failed: {text}");
    assert!(text.contains("names no commit"), "{text}");
    assert!(
        f.ssh_log()
            .contains("cargo build --release --offline -p letibot"),
        "{}",
        f.ssh_log()
    );
}

/// Host → laptop. The branch comes back as `remote/<host>/<short>`, the rows are caught up,
/// and the record goes: nothing forwards to a session that lives here.
#[test]
fn a_move_back_fetches_the_branch_and_clears_the_marker() {
    let f = Fixture::new("back-home");
    let out = f.migrate(&[SESSION, "--to", "lab2x1"]);
    assert!(out.status.success(), "{}", said(&out));

    let out = f.migrate(&[SESSION, "--to", "local"]);
    let text = said(&out);
    assert!(out.status.success(), "the move back failed: {text}");
    assert_eq!(
        f.local_lives_on(),
        None,
        "the copy here is the live one again: {text}"
    );
    assert_eq!(
        f.remote_lives_on("lab2x1"),
        Some(Some("local".to_string())),
        "and the host's copy says where it went"
    );
    assert!(
        !f.record().exists(),
        "there is no forward to find once the session is back"
    );
    assert_eq!(
        git_out(
            &f.checkout,
            &["rev-parse", &format!("refs/heads/remote/lab2x1/{SHORT}")]
        ),
        git_out(&f.checkout, &["rev-parse", "HEAD"]),
        "the branch came home under remote/<host>/<short>"
    );
    // One copy, three rows: the catch-up did not duplicate anything.
    let store = f.local_store();
    assert_eq!(store.session(SESSION).unwrap().unwrap().items, 3);
}

/// Host → host, relayed through this box. The source is wherever the marker says, and the
/// laptop's own row follows the hop.
#[test]
fn a_hidden_hop_moves_the_session_on_and_the_row_here_says_where() {
    let f = Fixture::new("host-to-host");
    let out = f.migrate(&[SESSION, "--to", "lab2x1"]);
    assert!(out.status.success(), "{}", said(&out));

    let out = f.migrate(&[SESSION, "--to", "lubuntu1"]);
    let text = said(&out);
    assert!(out.status.success(), "the hop failed: {text}");
    assert!(
        text.contains("lives on `lab2x1`"),
        "the source is where the marker says, not this box: {text}"
    );

    assert_eq!(
        f.remote_lives_on("lubuntu1"),
        Some(None),
        "the new host's copy is live: {text}"
    );
    assert_eq!(
        f.remote_lives_on("lab2x1"),
        Some(Some("lubuntu1".to_string())),
        "the old host's copy names where it went"
    );
    assert_eq!(
        f.local_lives_on().as_deref(),
        Some("lubuntu1"),
        "and the laptop's row — the index every surface reads — follows the hop"
    );
    let there = f.remote_store("lubuntu1");
    assert!(
        there.session(SESSION).unwrap().is_some(),
        "the rows arrived at the second host"
    );
    assert!(
        f.remote_checkout("lubuntu1").is_dir(),
        "and so did the tree"
    );
}

/// A host that is not in the table is refused by name, and the names it does have are the next
/// step. One line, before any ssh is made and before anything moves, so a typo in `--to` cannot
/// leave a half-moved session behind.
#[test]
fn a_host_that_is_not_declared_is_refused_by_name_and_lists_the_ones_that_are() {
    let f = Fixture::new("unknown-host");
    let out = f.migrate(&[SESSION, "--to", "nosuchhost"]);
    let text = said(&out);
    assert!(
        !out.status.success(),
        "a host nobody declared is not a move: {text}"
    );
    assert!(
        text.contains("`nosuchhost` is not a host in"),
        "the refusal names the host it did not find: {text}"
    );
    assert!(
        text.contains("It has: lab2x1, lubuntu1"),
        "and the next step is the hosts the file does have: {text}"
    );
    assert_eq!(f.local_lives_on(), None, "nothing was marked");
    assert!(
        f.ssh_log().is_empty(),
        "nothing reached a host: {}",
        f.ssh_log()
    );
}

/// Quiesce refuses rather than waiting out a session stopped on a card. The card is the one
/// state a person has to clear, and a verb that waited for them would look like a hang.
#[test]
fn a_session_stopped_on_a_card_is_refused_and_nothing_moves() {
    let f = Fixture::new("on-a-card");
    // A real daemon, in this process, on the socket the launcher's key says this folder's
    // daemon listens on - with its activity saying "stopped on a card".
    let registry = Registry::new();
    registry
        .create(SESSION, "the one that moves", SessionWiring::default())
        .expect("a session to hold");
    if let Some(hub) = registry.get(SESSION) {
        hub.publish(SessionEvent::ActivityChanged {
            activity: Activity::of(vec![Waiting::Ask("adj-1".into())]),
        });
    }
    let rundir = f.run.join("letibot");
    std::fs::create_dir_all(&rundir).unwrap();
    let socket = rundir.join(format!("{}.sock", key12(&f.checkout)));
    let server = serve_registry_rooted(registry.clone(), &socket, FOREIGN_TREE).expect("bind");

    let out = f.migrate(&[SESSION, "--to", "lab2x1", "--patience", "2"]);
    let text = said(&out);
    assert!(
        !out.status.success(),
        "a card must not be waited out: {text}"
    );
    assert!(
        text.contains("stopped on a card"),
        "the refusal has to say WHY it will not wait: {text}"
    );
    assert_eq!(
        f.local_lives_on(),
        None,
        "nothing was marked, so nothing moved: {text}"
    );
    assert!(
        f.remote_lives_on("lab2x1").is_none(),
        "and no store was made on the host: {text}"
    );
    assert!(!f.record().exists());

    server.shutdown();
}

/// A daemon that takes the connection and never says what the session is doing is not a session
/// at rest. Silence is refused once the patience runs out, and nothing moves.
#[test]
fn a_daemon_that_never_answers_is_not_read_as_at_rest() {
    let f = Fixture::new("silent");
    let rundir = f.run.join("letibot");
    std::fs::create_dir_all(&rundir).unwrap();
    let socket = rundir.join(format!("{}.sock", key12(&f.checkout)));
    let listener = std::os::unix::net::UnixListener::bind(&socket).expect("bind");
    let held = std::thread::spawn(move || {
        let mut kept = Vec::new();
        for c in listener.incoming().take(4).flatten() {
            kept.push(c);
        }
        std::thread::sleep(std::time::Duration::from_secs(10));
    });

    let out = f.migrate(&[SESSION, "--to", "lab2x1", "--patience", "1"]);
    let text = said(&out);
    assert!(!out.status.success(), "silence is not rest: {text}");
    assert!(
        text.contains("is not known"),
        "the refusal says the state was never heard: {text}"
    );
    assert_eq!(f.local_lives_on(), None, "nothing was marked: {text}");
    assert!(f.remote_lives_on("lab2x1").is_none(), "{text}");
    drop(held);
}

/// A host with no provider keys is refused before a byte moves, and `--copy-keys` is the way
/// to give it some - copied, mode 600, never printed.
#[test]
fn a_host_without_provider_keys_is_refused_unless_the_keys_are_copied() {
    let f = Fixture::new("keys");
    // A host that has none - removed here, because the fixture gives every host its own keys so
    // that the other cases are about the move and not about this refusal.
    std::fs::remove_file(f.remotes.join("lab2x1/.config/letibot/providers.toml")).unwrap();
    let out = f.migrate(&[SESSION, "--to", "lab2x1"]);
    let text = said(&out);
    assert!(!out.status.success(), "no keys, no move: {text}");
    assert!(
        text.contains("providers.toml"),
        "the refusal names the file: {text}"
    );
    assert!(text.contains("--copy-keys"), "{text}");
    assert!(f.remote_lives_on("lab2x1").is_none(), "{text}");

    // And with the flag: the file goes over, mode 600, and the move completes.
    std::fs::create_dir_all(f.home.join(".config/letibot")).unwrap();
    let secret = "secret-key-value-that-must-not-be-printed\n";
    std::fs::write(f.home.join(".config/letibot/providers.toml"), secret).unwrap();
    let out = f.migrate(&[SESSION, "--to", "lab2x1", "--copy-keys"]);
    let text = said(&out);
    assert!(out.status.success(), "{text}");
    assert!(
        !text.contains("secret-key-value"),
        "the keys must never be printed: {text}"
    );
    let there = f.remotes.join("lab2x1/.config/letibot/providers.toml");
    assert_eq!(std::fs::read_to_string(&there).unwrap(), secret);
    use std::os::unix::fs::PermissionsExt;
    let mode = std::fs::metadata(&there).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600, "the keys land mode 600, not 644");
}

/// A step that gets no answer is killed at its bound, on the second caller of an ssh call. The fake ssh sleeps for ever, so the whole run is one `STEP_BOUND`. The breaker is
/// NOT measured here: every invocation is its own process, and the breaker is per process.
#[test]
fn a_step_that_never_answers_is_killed_at_its_bound() {
    use std::time::Instant;
    let f = Fixture::new("hang");
    f.write_fake_ssh_with("case \"$*\" in *lubuntu1*) sleep 300 ;; esac\n");
    let began = Instant::now();
    let out = f.migrate(&[SESSION, "--to", "lubuntu1"]);
    let took = began.elapsed();
    let text = said(&out);
    assert!(
        !out.status.success(),
        "a host that never answers is a refusal: {text}"
    );
    assert!(
        took < letibot_tools::remote::STEP_BOUND * 3,
        "the verb came back inside its bound ({took:?}): {text}"
    );
    assert!(
        text.contains("lubuntu1") && text.contains("got no answer within"),
        "the refusal names the host and the bound: {text}"
    );
    assert!(
        text.contains("killed rather than waited on"),
        "and what was done about it: {text}"
    );
    assert_eq!(
        f.local_lives_on(),
        None,
        "nothing was moved, and no marker says otherwise"
    );
}

// --- a workspace that is a folder, not a repository -------------------------------------------

/// A copy needs `rsync`, and a box without it proves nothing about one: the tests that copy skip,
/// loudly, rather than failing on a machine that has never had rsync.
fn have_rsync() -> bool {
    std::process::Command::new("sh")
        .args(["-c", "command -v rsync >/dev/null 2>&1"])
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// Whether `--src` would find a tree by walking up from this test's binary - which it does not on a
/// target dir on its own disk, and does in a worktree that builds in place. The half of a test that
/// needs "no tree anywhere above me" can only be run when this says no.
fn a_default_src_is_above_the_binary() -> bool {
    let mut dir = Path::new(env!("CARGO_BIN_EXE_letibot-multi"))
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_default();
    for _ in 0..4 {
        if dir.join("crates/harnessd").is_dir() && dir.join("Cargo.toml").is_file() {
            return true;
        }
        let Some(parent) = dir.parent() else { break };
        dir = parent.to_path_buf();
    }
    false
}

/// A workspace with no `.git` in it has no HEAD to carry, so `--tree rsync` is what moves it: the
/// copy lands where `--host-path` says, and the excludes - `target/` always, and whatever the
/// folder's own `.letibotignore` names - are what did NOT arrive.
#[test]
fn a_plain_folder_moves_with_rsync_and_lands_where_the_host_path_says() {
    if !have_rsync() {
        eprintln!("skipping: this box has no rsync to copy with");
        return;
    }
    let f = Fixture::plain("folder-rsync");
    let dest = f.remotes.join("lab2x1").join("planner-loop");
    let out = f.migrate(&[
        SESSION,
        "--to",
        "lab2x1",
        "--host-path",
        &dest.display().to_string(),
    ]);
    let text = said(&out);
    let log = f.ssh_log();
    assert!(out.status.success(), "the move failed: {text}");
    assert!(
        text.contains("is not a git repository"),
        "the verb says why this is not a branch: {text}"
    );
    assert!(text.contains("rsync"), "and which way it went: {text}");
    assert!(
        text.contains("leaving out target/, scratch/"),
        "what the copy leaves out is said: {text}"
    );

    // The folder arrived, minus what a copy leaves out.
    assert!(
        dest.join("plan.md").is_file(),
        "the workspace landed at {}: {text}",
        dest.display()
    );
    assert!(
        dest.join("data/notes.txt").is_file(),
        "a subdirectory travels"
    );
    assert!(dest.join(".letibotignore").is_file());
    assert!(
        !dest.join("target/build.o").exists(),
        "a build directory is rebuilt where it lands, not copied"
    );
    assert!(
        !dest.join("scratch/big.bin").exists(),
        "`.letibotignore` named `scratch/` and the copy left it out"
    );
    // The copy rode this connection's own ssh - it is not a bare `rsync -e ssh` that would ignore
    // the host table's key, flags and control socket.
    assert!(
        log.contains("rsync --server"),
        "rsync dialled through the fake ssh:\n{log}"
    );

    // The host's row names the folder the session works in there. A folder move has no placement
    // under the migration root, because that shape is a git one and this is not a git workspace.
    let there = f.remote_store_at("lab2x1", &dest);
    let row = there.session(SESSION).unwrap().expect("the row moved");
    assert_eq!(row.workspace_root, dest.display().to_string());
    assert_eq!(f.remote_lives_on("lab2x1"), Some(None), "{text}");
    assert_eq!(f.local_lives_on().as_deref(), Some("lab2x1"));
    // And the record has no branch, because a folder has none.
    let body = std::fs::read_to_string(f.record()).unwrap();
    assert!(body.contains("\"branch\": \"\""), "a folder move: {body}");
    let started = log
        .lines()
        .find(|l| l.contains("harnessd --workspace"))
        .expect("a daemon was started on the host");
    assert!(started.contains("planner-loop"), "{started}");
}

/// A folder asked to go as a branch is refused, and the refusal is the report's own sentence with
/// the two ways that DO fit a folder named in it: the verb does not quietly copy instead of what
/// the operator asked for, because `--tree git` is a claim about a commit that a folder cannot make.
#[test]
fn a_folder_asked_to_go_as_a_branch_is_refused_with_the_two_ways_that_fit() {
    let f = Fixture::plain("folder-as-git");
    let out = f.migrate(&[SESSION, "--to", "lab2x1", "--tree", "git"]);
    let text = said(&out);
    assert!(
        !out.status.success(),
        "a folder has no HEAD, and `--tree git` asks for one: {text}"
    );
    assert!(
        text.contains("is not a git repository, so there is no HEAD to carry"),
        "the refusal says what is missing: {text}"
    );
    assert!(
        text.contains("--tree rsync") && text.contains("--tree there"),
        "{text}"
    );
    assert_eq!(f.local_lives_on(), None, "nothing was moved: {text}");
}

/// `--tree git` and `--host-path` together name two placements for one checkout, and neither wins:
/// a git move lands where it puts a checkout. The refusal says which flag to drop.
#[test]
fn a_host_path_and_a_branch_are_two_placements_and_are_refused_together() {
    let f = Fixture::new("git-and-host-path");
    let dest = f.remotes.join("lab2x1").join("somewhere-else");
    let out = f.migrate(&[
        SESSION,
        "--to",
        "lab2x1",
        "--tree",
        "git",
        "--host-path",
        &dest.display().to_string(),
    ]);
    let text = said(&out);
    assert!(!out.status.success(), "one placement, not two: {text}");
    assert!(
        text.contains("--host-path") && text.contains("--tree git"),
        "the refusal names both flags it cannot use together: {text}"
    );
    assert_eq!(f.local_lives_on(), None, "nothing was moved: {text}");
}

/// The other shape of the same fact: an operator who keeps one folder at one path on two boxes, so
/// the workspace is ALREADY there. `--tree there` copies nothing, checks the path, and moves the
/// rows - which is what a 3.1 GB folder costs when it does not have to be copied.
#[test]
fn a_folder_already_on_the_host_moves_with_there_and_copies_nothing() {
    let f = Fixture::plain("folder-there");
    let dest = f.remotes.join("lab2x1").join("planner-loop");
    std::fs::create_dir_all(&dest).unwrap();
    std::fs::write(dest.join("the-hosts-own.txt"), "written on the host\n").unwrap();

    let out = f.migrate(&[
        SESSION,
        "--to",
        "lab2x1",
        "--tree",
        "there",
        "--host-path",
        &dest.display().to_string(),
    ]);
    let text = said(&out);
    assert!(out.status.success(), "the move failed: {text}");
    assert!(
        text.contains("already a folder on `lab2x1`"),
        "the verb says it copied nothing: {text}"
    );
    assert!(
        dest.join("the-hosts-own.txt").is_file(),
        "the host's own file is untouched"
    );
    assert!(
        !dest.join("plan.md").exists(),
        "`there` copies nothing over the folder it was given: {text}"
    );
    assert!(
        !f.ssh_log().contains("rsync --server"),
        "no copy ran at all:\n{}",
        f.ssh_log()
    );

    let there = f.remote_store_at("lab2x1", &dest);
    let row = there.session(SESSION).unwrap().expect("the row moved");
    assert_eq!(row.workspace_root, dest.display().to_string());
    assert_eq!(f.remote_lives_on("lab2x1"), Some(None), "{text}");
    assert_eq!(f.local_lives_on().as_deref(), Some("lab2x1"));
}

/// No `--host-path` means the SAME absolute path on the other box, which is exactly how a folder
/// session is usually kept: one path, two machines.
#[test]
fn there_without_a_host_path_means_the_same_absolute_path() {
    let f = Fixture::plain("there-default");
    let out = f.migrate(&[SESSION, "--to", "lab2x1", "--tree", "there"]);
    let text = said(&out);
    assert!(out.status.success(), "the move failed: {text}");
    let there = f.remote_store_at("lab2x1", &f.checkout);
    let row = there.session(SESSION).unwrap().expect("the row moved");
    assert_eq!(
        row.workspace_root,
        f.checkout.display().to_string(),
        "the host's row names the same path the source has: {text}"
    );
}

/// A path that is not on the host is refused BY NAME, and before the session is stopped: a move
/// that cannot place the workspace has no business interrupting the conversation that is running.
#[test]
fn there_naming_a_path_that_is_not_on_the_host_is_refused_and_the_path_is_named() {
    let f = Fixture::plain("there-missing");
    let dest = f.remotes.join("lab2x1").join("nowhere-at-all");
    let out = f.migrate(&[
        SESSION,
        "--to",
        "lab2x1",
        "--tree",
        "there",
        "--host-path",
        &dest.display().to_string(),
    ]);
    let text = said(&out);
    assert!(
        !out.status.success(),
        "a folder that is not on the host must not move a session: {text}"
    );
    assert!(
        text.contains("nowhere-at-all"),
        "the refusal names the path it looked for: {text}"
    );
    assert!(
        text.contains("--tree rsync"),
        "and the way that would put it there: {text}"
    );
    assert!(text.contains("Nothing was moved"), "{text}");
    // Nothing happened at all - not even the marker, and the session was never shut.
    assert_eq!(
        f.local_lives_on(),
        None,
        "the session still lives here: {text}"
    );
    assert!(
        !f.remote_data("lab2x1").join("shared.db").is_file(),
        "no rows were written to the host"
    );
    assert!(!f.record().exists(), "and no record was left here");
    let log = f.ssh_log();
    assert!(
        !log.contains("--mark"),
        "the source was never marked:\n{log}"
    );
    assert!(
        !log.contains("harnessd --workspace"),
        "and no daemon was started:\n{log}"
    );
}

/// `--src` is asked for only when a build is actually needed. A host that already runs this build
/// needs no tree, so a box with an installed binary and no checkout moves; a host that does not run
/// it is still told that a tree is what is missing.
#[test]
fn no_src_is_asked_when_the_host_already_runs_this_build() {
    let stamp = letibot_bridge::exe_stamp::mine().to_string();
    let Some(commit) = stamp
        .split_once('+')
        .map(|(_, c)| c.to_string())
        .filter(|c| c.len() >= 7 && c.chars().all(|ch| ch.is_ascii_hexdigit()))
    else {
        eprintln!("skipping: this binary's build stamp names no commit ({stamp})");
        return;
    };
    let f = Fixture::new("no-src");
    f.install_harnessd(
        "lab2x1",
        &format!("harnessd {} {commit}", env!("CARGO_PKG_VERSION")),
    );
    let out = f.migrate_without_src(&[SESSION, "--to", "lab2x1"]);
    let text = said(&out);
    assert!(
        out.status.success(),
        "a host that runs this build needs no tree: {text}"
    );
    assert!(
        text.contains("using the host's installed harnessd"),
        "the host's own binary is what runs it: {text}"
    );
    assert!(
        !text.contains("--src"),
        "a flag whose answer would not be used was not asked for: {text}"
    );
    assert!(
        !f.ssh_log().contains("cargo build"),
        "and nothing was compiled:\n{}",
        f.ssh_log()
    );
    assert_eq!(f.remote_lives_on("lab2x1"), Some(None), "{text}");

    // The same box, a host that does NOT run this build: now the tree is needed, and the refusal
    // says that instead of pretending it could compile from nothing. Skipped when this binary has a
    // checkout above it, because then `--src` has a default and no refusal is owed.
    if a_default_src_is_above_the_binary() {
        eprintln!("skipping the half that needs no tree above the binary: one is above it");
        return;
    }
    let g = Fixture::new("no-src-build");
    let out = g.migrate_without_src(&[SESSION, "--to", "lab2x1"]);
    let text = said(&out);
    assert!(
        !out.status.success(),
        "a build with no tree cannot happen, so the verb says so: {text}"
    );
    assert!(
        text.contains("--src"),
        "the refusal names the flag it needs: {text}"
    );
    assert!(text.contains("Nothing was moved"), "{text}");
    assert_eq!(g.local_lives_on(), None, "the session is where it was");
}

// --- which store on the far side the rows go into -------------------------------------------------

/// A session whose rows come out of a SPLIT store - which is every box an operator runs - carries
/// `session.project`, and a single file inside the migration root has never had that column. The
/// rows land in the store that box's own `letibot` reads: `~/.local/share/letibot`, its index and
/// the project file that index names. mac1 #4664: `--to arangodb1` exported 43 transcripts and
/// 22401 items, and arangodb1 refused to read them.
#[test]
fn a_split_store_lands_in_the_hosts_own_data_directory() {
    let f = Fixture::split("split-destination");
    let out = f.migrate(&[SESSION, "--to", "lab2x1"]);
    let text = said(&out);
    assert!(out.status.success(), "the move failed: {text}");

    let data = f.remote_data("lab2x1");
    assert!(
        data.join("shared.db").is_file(),
        "no index in the host's own data directory {}: {text}",
        data.display()
    );
    let key = project_key(&f.remote_checkout("lab2x1").display().to_string());
    let project = data.join("projects").join(format!("{key}.db"));
    assert!(
        project.is_file(),
        "the index names project {key} and the file it names is not there: {}",
        project.display()
    );

    let there = f.remote_store("lab2x1");
    assert_eq!(
        there.session_project(SESSION).unwrap().as_deref(),
        Some(key.as_str()),
        "the row names the file its history actually landed in"
    );
    assert_eq!(
        there.load_transcript("tr-1").unwrap().items.len(),
        3,
        "the history is readable through the index, the way any verb on that box reads it"
    );
    assert_eq!(
        f.remote_lives_on("lab2x1"),
        Some(None),
        "the host's copy is live: {text}"
    );
    assert_eq!(f.local_lives_on().as_deref(), Some("lab2x1"));

    // The migration root got NO store: a daemon opened against the split set cannot see a file
    // beside the root, which is what made a moved session unopenable where it had just landed.
    assert!(
        !f.remote_legacy_store("lab2x1").exists(),
        "a single-file store was written inside the migration root"
    );

    // The moved daemon runs against the same store, so `letibot --session ID` on that box opens
    // the conversation its rows describe. The argument is pulled out of the logged script and
    // unquoted, because the line legitimately names the root twice more - the socket and the log
    // live in `{root}/.letibot` - so a `contains` over the whole line tests nothing.
    let log = f.ssh_log();
    let started = log
        .lines()
        .find(|l| l.contains("harnessd --workspace"))
        .expect("a daemon was started on the host");
    let daemon_store: String = started
        .split(" --store ")
        .nth(1)
        .and_then(|rest| rest.split(' ').next())
        .unwrap_or_default()
        .chars()
        .filter(|c| *c != '\'' && *c != '\\')
        .collect();
    assert_eq!(
        daemon_store,
        f.remote_data("lab2x1").display().to_string(),
        "the daemon's `--store` is the box's own data directory, not a file in the root:\n{started}"
    );
}

/// A box whose only store is a legacy `sessions.db`: the move refuses - it does not write into a
/// store the box's own daemons do not read - and the refusal says what is actually wrong. Not
/// `the destination build is not the build that wrote the file`, which mac1 #4664 printed for two
/// boxes at ONE commit, but the schema of the file it opened, named by path.
#[test]
fn a_host_with_only_a_legacy_store_is_refused_with_the_file_and_the_column() {
    let f = Fixture::split("legacy-only-far");
    let data = f.remote_data("lab2x1");
    std::fs::create_dir_all(&data).unwrap();
    let legacy = data.join("sessions.db");
    drop(Store::open(&legacy).expect("a legacy single-file store on the far box"));

    let out = f.migrate(&[SESSION, "--to", "lab2x1"]);
    let text = said(&out);
    assert!(
        !out.status.success(),
        "a single-file store cannot hold the row the file describes: {text}"
    );
    assert!(
        text.contains("sessions.db"),
        "the refusal names the store file it opened: {text}"
    );
    assert!(text.contains("project"), "and the column it lacks: {text}");
    assert!(
        !text.contains("not the build that wrote"),
        "it does not blame a build for a file's schema: {text}"
    );
    // Nothing moved: the session still lives here, and no store, marker, daemon or record says
    // otherwise.
    assert_eq!(
        f.local_lives_on(),
        None,
        "the session still lives here: {text}"
    );
    let log = f.ssh_log();
    assert!(!log.contains("--mark"), "nothing was marked:\n{log}");
    assert!(
        !log.contains("harnessd --workspace"),
        "and no daemon was started:\n{log}"
    );
    assert!(!f.record().exists(), "and no record was left here");
}

/// The same rule read from the other side: a session an OLDER build parked in a host's
/// `{root}/.letibot/sessions.db` is still found - the read asks that box's own store first and the
/// parked file second - and its rows go into the destination's own store. Without the second
/// candidate this change would strand every session an earlier build moved.
#[test]
fn a_session_parked_in_a_host_root_store_is_found_and_moved_on() {
    let f = Fixture::new("parked-on-host");
    f.park_on_host("lab2x1");
    let dest = f.remotes.join("lubuntu1").join("planner-loop");
    std::fs::create_dir_all(&dest).unwrap();
    let out = f.migrate(&[
        SESSION,
        "--to",
        "lubuntu1",
        "--tree",
        "there",
        "--host-path",
        &dest.display().to_string(),
    ]);
    let text = said(&out);
    assert!(out.status.success(), "the hop failed: {text}");

    // The export asked both stores, in order.
    let log = f.ssh_log();
    let exported = log
        .lines()
        .find(|l| l.contains("--export-session"))
        .expect("the source was exported over ssh");
    assert!(
        exported.contains(".local/share/letibot"),
        "the box's own store is asked first:\n{exported}"
    );
    assert!(
        exported.contains("letibot-remote/.letibot"),
        "and the parked file is asked too:\n{exported}"
    );

    // The rows arrived in the second host's own store, filed under the workspace it works in.
    let there = f.remote_store_at("lubuntu1", &dest);
    let row = there.session(SESSION).unwrap().expect("the row moved");
    assert_eq!(row.workspace_root, dest.display().to_string());
    assert_eq!(f.remote_lives_on("lubuntu1"), Some(None), "{text}");
    assert!(
        !f.remote_data("lubuntu1").join("sessions.db").exists(),
        "no single file was made beside the new host's set"
    );
    assert!(
        !f.remote_legacy_store("lubuntu1").exists(),
        "and nothing was written in its migration root"
    );

    // The parked copy says where it went, and this box's row follows the hop.
    let parked = Store::open(&f.remote_legacy_store("lab2x1")).unwrap();
    assert_eq!(
        parked
            .lives_on(SESSION)
            .unwrap()
            .map(|(on, _)| on)
            .as_deref(),
        Some("lubuntu1"),
        "the copy an older build left behind is marked like any other source"
    );
    assert_eq!(f.local_lives_on().as_deref(), Some("lubuntu1"));
}
