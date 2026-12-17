//! `--continue` opens a conversation - and a reviewer is not one. The launcher defines
//! `--continue` as *reopen the newest session in THIS workspace*, and the merge queue
//! spawns its reviewers as sessions - subagents of the session that enqueued the entry.

use std::path::{Path, PathBuf};

use letibot_tokencore::ledger::LedgerRow;
use letibot_tokencore::store::{SessionRecord, StablePrefixRecord, Store};
use letibot_transcript::{TranscriptItem, UserPart};

/// The workspace every fixture session is opened in.
const WS: &str = "/ws/one-project";

/// A scratch directory of this test's own, removed when it goes.
struct Scratch(PathBuf);

impl Scratch {
    fn new(tag: &str) -> Self {
        let n = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("the clock")
            .as_nanos();
        let p = letibot_sessionlog::testing::scratch_root()
            .join(format!("letibot-continue-{tag}-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&p).expect("scratch");
        Scratch(p)
    }

    fn store(&self) -> PathBuf {
        let path = self.0.join("sessions.db");
        Store::open(&path).expect("opening the store");
        path
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A session row with the four fields the resolution reads: where it was opened, what it is
/// called, the seat it was recorded in, and the session that spawned it.
fn session_row(
    store: &Store,
    id: &str,
    title: Option<&str>,
    role: Option<&str>,
    parent: Option<&str>,
) {
    session_row_in(store, id, title, role, parent, WS);
}

fn session_row_in(
    store: &Store,
    id: &str,
    title: Option<&str>,
    role: Option<&str>,
    parent: Option<&str>,
    workspace: &str,
) {
    store
        .put_session(&SessionRecord {
            id: id.into(),
            title: title.map(str::to_string),
            model_id: "m".into(),
            dialect_sha: "d".into(),
            workspace_root: workspace.into(),
            owner: "dead".into(),
            approvers: vec![],
            role: role.map(str::to_string),
            parent_session_id: parent.map(str::to_string),
        })
        .expect("the session row");
}

/// Give a session rows, and make sure the store's clock has passed `after_ms` FIRST.
/// Returns the `last_activity_ms` the store then reports, which is what the resolution
/// orders by.
fn rows_for(store: &Store, id: &str, rows: u32, after_ms: i64) -> i64 {
    wait_past(after_ms);
    let prefix = store
        .put_stable_prefix(&StablePrefixRecord {
            dialect_sha: "d".into(),
            system: format!("system of {id}"),
            tools_json: vec![],
            tokens: vec![1, 2, 3],
            h_init: [0u8; 32],
            vocab_source: "test".into(),
            effort: None,
        })
        .expect("the prefix row");
    let transcript = format!("{id}#t0");
    store
        .put_transcript(&transcript, id, &prefix)
        .expect("the transcript row");
    for seq in 0..rows {
        let tokens: Vec<u32> = vec![7, 8, 9];
        store
            .append_item(
                &transcript,
                seq,
                &TranscriptItem::User {
                    speaker: Default::default(),
                    parts: vec![UserPart::Text {
                        text: format!("row {seq} of {id}"),
                    }],
                },
                &LedgerRow {
                    item_id: format!("{transcript}.{seq}"),
                    // The prefix above is three tokens long, so the first row starts after
                    // them - the store refuses a row that starts anywhere else, because a
                    // resume rebuilds the chain from the prefix's length.
                    tok_offset: 3 + seq * 3,
                    tok_len: 3,
                    h_k: [0u8; 32],
                },
                &tokens,
            )
            .expect("a row");
    }
    // Read back what the store says rather than what this function believes: the stamp is the
    // store's, and it is the number the resolution orders by.
    store
        .session(id)
        .expect("reading")
        .expect("the row just written")
        .last_activity_ms
}

/// Wait until the store's own clock has passed `ms` - for a fixture whose time is stamped at write
/// time and cannot be moved afterwards.
fn wait_past(ms: i64) {
    let now = || {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0)
    };
    while now() <= ms {
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
}

/// A runtime dir beside the test's store, so the query never reads the box's live daemon records.
fn runtime_beside(store: &Path) -> PathBuf {
    let run = store
        .parent()
        .expect("a store in a scratch dir")
        .join("run");
    std::fs::create_dir_all(&run).expect("the runtime dir");
    run
}

/// A data home beside the test's store: `--store` names the store, and everything else the
/// daemon resolves from the data directory goes here rather than to the operator's.
fn data_beside(store: &Path) -> PathBuf {
    let data = store
        .parent()
        .expect("a store in a scratch dir")
        .join("data");
    std::fs::create_dir_all(&data).expect("the data home");
    data
}

/// The store query the launcher runs, as the launcher runs it: exit code, stdout, stderr.
fn latest(store: &Path) -> (i32, String, String) {
    let out = letibot_testenv::command(env!("CARGO_BIN_EXE_harnessd"))
        .arg("--store")
        .arg(store)
        .arg("--latest-session")
        .arg("--scope")
        .arg(WS)
        .env("XDG_RUNTIME_DIR", runtime_beside(store))
        .env("XDG_DATA_HOME", data_beside(store))
        // The walked-past rows are said under -v only; this file checks they are said at all.
        .env("LETIBOT_VERBOSE", "1")
        .output()
        .expect("running harnessd");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

/// [`latest`] with `--any-origin`: the pick the LAUNCHER asks for, because a folder's own
/// conversation may be one a bridge's seat opened.
fn latest_any_origin(store: &Path) -> (i32, String, String) {
    let out = letibot_testenv::command(env!("CARGO_BIN_EXE_harnessd"))
        .arg("--store")
        .arg(store)
        .arg("--latest-session")
        .arg("--any-origin")
        .arg("--scope")
        .arg(WS)
        .env("XDG_RUNTIME_DIR", runtime_beside(store))
        .env("XDG_DATA_HOME", data_beside(store))
        .env("LETIBOT_VERBOSE", "1")
        .output()
        .expect("running harnessd");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

/// `letibot --sessions --all`: the census, which is the only listing that groups rows - a plain
/// listing is the pick list of resumable conversations, and the group a reviewer lands in is
/// exactly what this asserts it is not one of.
fn listing(store: &Path) -> String {
    let out = letibot_testenv::command(env!("CARGO_BIN_EXE_harnessd"))
        .arg("--store")
        .arg(store)
        .arg("--list-sessions")
        .arg("--all")
        .arg("--scope")
        .arg(WS)
        .env("XDG_RUNTIME_DIR", runtime_beside(store))
        .env("XDG_DATA_HOME", data_beside(store))
        .output()
        .expect("running harnessd");
    assert_eq!(out.status.code(), Some(0), "the listing answers");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// The rows a listing puts in one group - the ids under that group's header, in the order
/// they were drawn. The listing is grouped (`cli.rs`'s `Query::List`)
fn group_of_rows(listed: &str, group: &str) -> Vec<String> {
    const GROUPS: [&str; 5] = ["mine", "subagents", "review queue", "packages", "one-shots"];
    let header = |l: &str| {
        GROUPS
            .iter()
            .find(|g| l.trim_start().starts_with(&format!("{g} (")))
            .copied()
    };
    let mut out = Vec::new();
    let mut current: Option<&str> = None;
    for line in listed.lines() {
        if let Some(g) = header(line) {
            current = Some(g);
            continue;
        }
        if current != Some(group) {
            continue;
        }
        // A row is ONE line now - `NAME  ROWS  AGE  ID` - so the id is its last word. These
        // fixtures name their sessions in a few characters, so the short id `short_id` draws is
        // the whole id.
        let id = line.split_whitespace().last().unwrap_or_default();
        if id.starts_with("s-") {
            out.push(id.to_string());
        }
    }
    out
}

/// The line the launcher reads is the conversation's id, with ten reviewers in the store
/// ahead of it - the operator's report, end to end.
#[test]
fn the_line_on_stdout_is_the_conversation_and_not_the_reviewer() {
    let scratch = Scratch::new("reviewer");
    let path = scratch.store();
    let store = Store::open(&path).expect("opening");

    session_row(&store, "s-mine", Some("the conversation"), None, None);
    let mine = rows_for(&store, "s-mine", 3, 0);

    // The queue's reviewers: children of that conversation, seated `gatekeeper`, their titles
    // cut from the review brief - and every one of them NEWER than anything the person said.
    let mut newer = mine;
    for i in 0..10 {
        let id = format!("s-gk-{i}");
        session_row(
            &store,
            &id,
            Some(&format!(
                "{} a subagent has finished work on a branch",
                letibot_sessionlog::GATEKEEPER_TITLE_PREFIX
            )),
            Some("gatekeeper"),
            Some("s-mine"),
        );
        newer = rows_for(&store, &id, 40, newer);
    }
    assert!(newer > mine, "the reviewers have to be the newer rows");

    let (code, stdout, stderr) = latest(&path);
    assert_eq!(code, 0, "a conversation was found: {stderr}");
    assert_eq!(
        stdout, "s-mine\n",
        "stdout is the id and nothing else — it is read as `$(harnessd --latest-session)`"
    );
    assert!(
        stderr.contains("not conversations"),
        "and the ten rows it walked past are said rather than silently dropped: {stderr}"
    );

    // And the listing agrees with the resolution. `--sessions` offers the conversation and no
    // reviewer, so the row `--continue` picks is one of them: two queries, one store, one
    // answer. The group a reviewer lands in is the point
    let listed = listing(&path);
    assert_eq!(
        group_of_rows(&listed, "mine"),
        ["s-mine"],
        "mine offers exactly the conversation `--continue` picked: {listed}"
    );
    assert!(
        group_of_rows(&listed, "subagents").is_empty(),
        "a reviewer is not one of the operator's subagents: {listed}"
    );
    assert_eq!(
        group_of_rows(&listed, "review queue").len(),
        10,
        "and all ten reviewers are the queue's: {listed}"
    );
    assert!(
        !group_of_rows(&listed, "mine")
            .iter()
            .chain(group_of_rows(&listed, "subagents").iter())
            .any(|id| id.starts_with("s-gk")),
        "no reviewer is offered as a conversation anywhere: {listed}"
    );
}

/// A workspace holding nothing but children says so, and exits 1 - which the launcher turns
/// into its own remedy. The sentence is the point: `no stored session` over a store that is not
/// empty sends a person looking for a fault that is not there.
#[test]
fn a_workspace_holding_nothing_but_children_says_so_and_exits_one() {
    let scratch = Scratch::new("children");
    let path = scratch.store();
    let store = Store::open(&path).expect("opening");

    // A sub-session whose parent row is not in this store - the same shape as one whose parent
    // was deleted, and the shape a `--scope` narrowing to a child's own workspace produces.
    session_row(
        &store,
        "s-orphan",
        Some("a child of a session that is gone"),
        Some("coder"),
        Some("s-parent-nobody-has"),
    );
    rows_for(&store, "s-orphan", 4, 0);

    let (code, stdout, stderr) = latest(&path);
    assert_eq!(code, 1, "there is nothing here to continue");
    assert!(stdout.is_empty(), "and no id to print: {stdout:?}");
    assert!(
        stderr.contains("sub-session") && stderr.contains("--session ID"),
        "the sentence names what is there and what to do about it: {stderr}"
    );
}

/// A session a BRIDGE's seat started is still the folder's own conversation. `origin = package`
/// is what a `--parent-seat` daemon records (`leticode_start`), and `is_conversation` refuses
/// that word - so `letibot --continue` in the operator's planner-loop was told "the session(s)
/// are all sub-sessions" over a conversation of 279 rows, and `--restart` stopped the daemon and
/// started nothing. The launcher asks with `--any-origin`, which reads the store's marks instead
/// of a guess at who typed: no parent edge, not one of the harness's own helpers, and rows.
#[test]
fn the_folders_own_conversation_is_continued_whatever_started_it() {
    let scratch = Scratch::new("any-origin");
    let path = scratch.store();
    let store = Store::open(&path).expect("opening");

    session_row(
        &store,
        "s-bridged",
        Some("the planner's conversation"),
        None,
        None,
    );
    store
        .set_session_origin("s-bridged", "package")
        .expect("the origin a bridge's seat records");
    let after = rows_for(&store, "s-bridged", 4, 0);
    // A newer child, which must never be the pick.
    session_row(
        &store,
        "s-child",
        Some("a task child"),
        Some("coder"),
        Some("s-bridged"),
    );
    rows_for(&store, "s-child", 9, after);

    // The strict rule refuses it, and now says which empty this is rather than calling a
    // conversation a sub-session.
    let (code, stdout, stderr) = latest(&path);
    assert_eq!(code, 1, "the strict pick walks past it: {stderr}");
    assert!(stdout.is_empty(), "and prints no id: {stdout:?}");
    assert!(
        stderr.contains("hold no conversation to reopen"),
        "and does not call a conversation a sub-session: {stderr}"
    );

    // The launcher's question finds it, and not the child.
    let (code, stdout, stderr) = latest_any_origin(&path);
    assert_eq!(code, 0, "the folder has a conversation: {stderr}");
    assert_eq!(
        stdout, "s-bridged\n",
        "stdout is the id and nothing else, as `$(harnessd --latest-session)` reads it: {stderr}"
    );
}

/// A PERSON'S `--continue` IS THEIR OWN CONVERSATION. `--any-origin` keeps a package's root so a
/// folder a seat opened is not read as empty - and a seat's root is newer than the operator's own by
/// definition, since it was started later. Picking "the newest qualifying row" therefore handed the
/// operator's typing to an agent's package, and `--restart` restarted that daemon. The operator's
/// row wins; a package's is the pick only when the folder holds no conversation of theirs.
#[test]
fn a_persons_continue_is_their_own_conversation_not_a_seats() {
    let scratch = Scratch::new("any-origin-operator");
    let path = scratch.store();
    let store = Store::open(&path).expect("opening");

    // The operator's own conversation, then a seat's start in the same folder: the newer row.
    session_row(
        &store,
        "s-mine",
        Some("the operator's conversation"),
        None,
        None,
    );
    let after = rows_for(&store, "s-mine", 3, 0);
    session_row(&store, "s-seat", Some("a brief for a package"), None, None);
    store
        .set_session_origin("s-seat", "package")
        .expect("the origin a bridge's seat records");
    rows_for(&store, "s-seat", 5, after);

    let (code, stdout, stderr) = latest_any_origin(&path);
    assert_eq!(code, 0, "the folder has a conversation: {stderr}");
    assert_eq!(
        stdout, "s-mine\n",
        "the pick is the person's own, not the newer seat's: {stderr}"
    );

    // And a folder holding no conversation of theirs still hands back the seat's - the case
    // `--any-origin` exists for.
    let seat_only = Scratch::new("any-origin-seat-only");
    let path = seat_only.store();
    let store = Store::open(&path).expect("opening");
    session_row(
        &store,
        "s-seat-only",
        Some("a brief for a package"),
        None,
        None,
    );
    store
        .set_session_origin("s-seat-only", "package")
        .expect("the origin a bridge's seat records");
    rows_for(&store, "s-seat-only", 4, 0);
    let (code, stdout, stderr) = latest_any_origin(&path);
    assert_eq!(
        code, 0,
        "the seat's root is still the folder's own: {stderr}"
    );
    assert_eq!(stdout, "s-seat-only\n", "{stderr}");
}

/// A workspace recorded under another spelling - a migrated Mac path or a symlink - is the same
/// folder on this box. A scope on the canonical path must include it, and an exact match must
/// beat a newer worktree underneath: otherwise `--continue` hands the parent's restart a child.
#[cfg(unix)]
#[test]
fn a_symlinked_workspace_is_in_scope_and_beats_a_worktree_under_it() {
    let scratch = Scratch::new("symlink-scope");
    let path = scratch.store();
    let store = Store::open(&path).expect("opening");
    let real = scratch.0.join("project");
    let alias = scratch.0.join("project-alias");
    let worktree = real.join("worktrees/wt");
    std::fs::create_dir_all(&worktree).expect("dirs");
    std::os::unix::fs::symlink(&real, &alias).expect("symlink");

    session_row_in(
        &store,
        "s-parent",
        Some("the parent conversation"),
        None,
        None,
        &alias.to_string_lossy(),
    );
    let after = rows_for(&store, "s-parent", 3, 0);
    session_row_in(
        &store,
        "s-worktree",
        Some("a worktree conversation"),
        None,
        None,
        &worktree.to_string_lossy(),
    );
    rows_for(&store, "s-worktree", 5, after);

    let out = letibot_testenv::command(env!("CARGO_BIN_EXE_harnessd"))
        .arg("--store")
        .arg(&path)
        .arg("--latest-session")
        .arg("--any-origin")
        .arg("--scope")
        .arg(&real)
        .env("XDG_RUNTIME_DIR", runtime_beside(&path))
        .env("XDG_DATA_HOME", data_beside(&path))
        .output()
        .expect("running harnessd");
    assert_eq!(
        out.status.code(),
        Some(0),
        "the parent's row is in scope through its canonical path: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "s-parent\n",
        "the exact canonical workspace wins over the newer worktree below it: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// A folder holding only a one-shot's leftover is not a folder of children, and the sentence has
/// to say so: the earlier one named task children for every kind of row it walked past.
#[test]
fn a_folder_of_leftovers_is_not_called_a_folder_of_sub_sessions() {
    let scratch = Scratch::new("leftovers");
    let path = scratch.store();
    let store = Store::open(&path).expect("opening");
    session_row(&store, "s-oneshot", Some("a run from a script"), None, None);
    store
        .set_session_origin("s-oneshot", "one_shot")
        .expect("the origin a --prompt run records");
    rows_for(&store, "s-oneshot", 2, 0);

    let (code, _, stderr) = latest_any_origin(&path);
    assert_eq!(code, 1, "a one-shot's row is not a conversation to reopen");
    assert!(
        stderr.contains("hold no conversation to reopen")
            && stderr.contains("0 sub-session(s) and 1 other row(s)"),
        "the sentence counts them for what they are: {stderr}"
    );
}

/// `--show-session` carries the project file the row's history is in, which is the one fact the
/// row's own file cannot hold. A single-file store has no such key, and `-` is that answer.
#[test]
fn show_session_says_which_project_file_the_row_is_in() {
    let scratch = Scratch::new("project");
    let path = scratch.store();
    let store = Store::open(&path).expect("opening");
    session_row(&store, "s-shown", Some("a conversation"), None, None);

    let out = letibot_testenv::command(env!("CARGO_BIN_EXE_harnessd"))
        .arg("--store")
        .arg(&path)
        .arg("--show-session")
        .arg("s-shown")
        .env("XDG_RUNTIME_DIR", runtime_beside(&path))
        .env("XDG_DATA_HOME", data_beside(&path))
        .output()
        .expect("running harnessd");
    assert_eq!(out.status.code(), Some(0), "the query answers");
    let said = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(said.contains("project   -\n"), "{said}");
    assert!(said.contains("workspace /ws/one-project\n"), "{said}");
}

/// `harnessd --show-session ID` whole, as the launcher reads it.
fn show(path: &Path, id: &str) -> String {
    let out = letibot_testenv::command(env!("CARGO_BIN_EXE_harnessd"))
        .arg("--store")
        .arg(path)
        .arg("--show-session")
        .arg(id)
        .env("XDG_RUNTIME_DIR", runtime_beside(path))
        .env("XDG_DATA_HOME", data_beside(path))
        .output()
        .expect("running harnessd");
    assert_eq!(out.status.code(), Some(0), "the query answers");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// `--show-session` prints the DOOR the session answers from, and `-` for one answering on the
/// local server. The launcher reads that row before refusing an attach over what the local port
/// serves: a session on a door submits no token ids to that server, so its model is no fact about
/// the session (arangodb1, 2026-12-15).
#[test]
fn show_session_prints_the_door_the_session_answers_from() {
    let scratch = Scratch::new("provider");
    let path = scratch.store();
    let store = Store::open(&path).expect("opening");
    session_row(&store, "s-door", Some("on a door"), None, None);
    session_row(&store, "s-local", Some("answering locally"), None, None);
    store
        .set_provider_choice("s-door", Some("kimi-code-global"))
        .expect("the door row");

    let door = show(&path, "s-door");
    assert!(
        door.contains("provider  kimi-code-global\n"),
        "the door is on its own line: {door}"
    );
    let local = show(&path, "s-local");
    assert!(local.contains("provider  -\n"), "{local}");
}

/// Every session is ONE line: the name, its rows, how long ago it moved, and - for a row somebody
/// named - the short id `--session` also takes. An unnamed session leads with its id, which is its
/// only handle, so its id is not printed a second time.
#[test]
fn the_listing_is_one_line_per_row_and_never_repeats_an_id() {
    let scratch = Scratch::new("names");
    let path = scratch.store();
    let store = Store::open(&path).expect("opening");
    session_row(&store, "s-named", Some("stroppy-conformity"), None, None);
    session_row(&store, "s-bare", None, None, None);
    rows_for(&store, "s-named", 1, 0);
    rows_for(&store, "s-bare", 1, 0);

    let listed = listing(&path);
    let lines: Vec<&str> = listed.lines().collect();
    let at = lines
        .iter()
        .position(|l| l.starts_with("stroppy-conformity"))
        .unwrap_or_else(|| panic!("the name leads its row:\n{listed}"));
    assert_eq!(
        lines[at].split_whitespace().last(),
        Some("s-named"),
        "the name leads and the id closes the same line:\n{listed}"
    );
    assert_eq!(
        lines[at]
            .split_whitespace()
            .filter(|w| *w == "s-named")
            .count(),
        1,
        "a row prints its id once:\n{listed}"
    );
    let bare = lines
        .iter()
        .find(|l| l.starts_with("s-bare"))
        .unwrap_or_else(|| panic!("an unnamed session leads with its id:\n{listed}"));
    assert_eq!(
        bare.split_whitespace().filter(|w| *w == "s-bare").count(),
        1,
        "and an untitled row leads with its id, so it prints it once:\n{listed}"
    );
    assert!(
        !lines.iter().any(|l| l.trim_start().starts_with(WS)),
        "the workspace is not on a line of its own:\n{listed}"
    );
}
