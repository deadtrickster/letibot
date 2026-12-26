//! The split layout: every table in exactly one file, a file from a newer build refused by name, and
//! a second open of a set that is not a second connection. Each runs on its own `$TMPDIR` directory.

use std::path::Path;
use std::sync::Arc;

use rusqlite::{Connection, params};

use super::split::{
    self, LEGACY_SHARED_TABLES, Place, StoreFile, StoreSet, holds, place_of, tables_in,
};
use super::{SCHEMA_VERSION, Store};
use crate::apparatus;

/// A project key, shaped like the folder hash `scripts/letibot` computes.
const KEY: &str = "42ce9f1aae08";

/// A directory of this test's own. The name carries the test's, so eight threads of this binary
/// cannot collide, and a killed run's leftovers are removed before anything opens them.
fn temp(name: &str) -> letibot_testenv::TempDir {
    let dir = letibot_testenv::TempDir::new(&format!("store-split-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("a temp directory");
    dir
}

/// The tables a connection holds. `sqlite_%` is SQLite's own bookkeeping, not the schema.
fn table_names(conn: &Connection) -> Vec<String> {
    let mut stmt = conn
        .prepare(
            "SELECT name FROM sqlite_master
              WHERE type = 'table' AND name NOT LIKE 'sqlite_%' ORDER BY name",
        )
        .expect("a statement");
    stmt.query_map([], |row| row.get::<_, String>(0))
        .expect("the table list")
        .filter_map(std::result::Result::ok)
        .collect()
}

/// The tables a FILE holds, on a connection of the test's own: `Store::open` migrates what it opens,
/// and this has to see the file as the set left it.
fn tables_in_file(path: &Path) -> Vec<String> {
    table_names(&Connection::open(path).expect("a connection to the file"))
}

fn file_label(file: StoreFile) -> &'static str {
    match file {
        StoreFile::Shared => "shared.db",
        StoreFile::Project => "projects/<key>.db",
    }
}

/// This process's descriptors on anything under `dir`, from `/proc/self/fd`: the honest count of
/// connections, where `Store::live` is a process-wide number another test can move under this one.
fn descriptors_under(dir: &Path) -> usize {
    let Some(name) = dir.file_name().map(|n| n.to_string_lossy().into_owned()) else {
        return 0;
    };
    let Ok(entries) = std::fs::read_dir("/proc/self/fd") else {
        return 0;
    };
    entries
        .filter_map(|entry| entry.ok())
        .filter(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .parse::<i32>()
                .is_ok_and(|fd| fd > 2)
        })
        .filter(|entry| {
            std::fs::read_link(entry.path())
                .map(|target| target.to_string_lossy().contains(&name))
                .unwrap_or(false)
        })
        .count()
}

/// Every table the current schema creates is named by the assignment, and the two legacy archive
/// names are routed without being created: a table added with no assignment fails here BY NAME.
#[test]
fn every_table_the_schema_creates_is_assigned() {
    let fresh = Store::open_in_memory().expect("an in-memory store");
    let created = table_names(&fresh.connection());
    let unnamed: Vec<&String> = created
        .iter()
        .filter(|table| place_of(table).is_none())
        .collect();
    assert!(
        unnamed.is_empty(),
        "tables the schema creates with no file in the assignment: {unnamed:#?}"
    );
    for table in LEGACY_SHARED_TABLES {
        assert_eq!(place_of(table), Some(Place::Shared), "{table}");
        assert!(
            !created.iter().any(|name| name == table),
            "a fresh store created {table}, which only the v24 arm's archive has"
        );
    }
}

/// § Table assignment both ways round: every table in the two lists is in the file the assignment
/// gives it and in neither other, and neither file holds a table that is not its own.
#[test]
fn every_table_is_in_exactly_one_file() {
    let dir = temp("partition");
    let set = StoreSet::open(&dir, KEY).expect("a set");
    let in_files = [
        (
            StoreFile::Shared,
            tables_in_file(&set.path(StoreFile::Shared)),
        ),
        (
            StoreFile::Project,
            tables_in_file(&set.path(StoreFile::Project)),
        ),
    ];
    let mut wrong = Vec::new();
    for (file, names) in &in_files {
        for table in tables_in(*file) {
            if !names.iter().any(|name| name == table) {
                wrong.push(format!("{table} is missing from {}", file_label(*file)));
            }
        }
        for table in names {
            if !holds(*file, table) {
                wrong.push(format!(
                    "{} holds {table}, which is not its table",
                    file_label(*file)
                ));
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// A project file written by a newer build refuses to open, and the refusal says
/// which file and which two versions - all a person staring at a daemon that will not start gets.
#[test]
fn a_newer_project_file_is_refused_by_name() {
    let dir = temp("newer");
    let path = {
        let set = StoreSet::open(&dir, KEY).expect("a set");
        set.path(StoreFile::Project)
    };
    let newer = SCHEMA_VERSION + 1;
    let conn = Connection::open(&path).expect("the project file");
    conn.execute("UPDATE schema_version SET version = ?1", params![newer])
        .expect("a newer stamp");
    conn.execute(
        "UPDATE schema_reader_floor SET min_reader = ?1",
        params![newer],
    )
    .expect("a floor above this build");
    drop(conn);
    let refused = StoreSet::open(&dir, KEY)
        .err()
        .expect("a project file from a newer build is refused");
    let said = refused.to_string();
    assert!(said.contains(&path.display().to_string()), "{said}");
    assert!(said.contains(&newer.to_string()), "{said}");
    assert!(said.contains(&SCHEMA_VERSION.to_string()), "{said}");
}

/// Opening the set twice in one process is a no-op, not a second connection. The
/// count is this directory's own descriptors, which no other test in the binary can move.
#[test]
fn opening_the_set_twice_is_not_a_second_connection() {
    let Some(_) = apparatus::applies(
        "a /proc/self/fd descriptor census",
        cfg!(target_os = "linux"),
    ) else {
        return;
    };
    let dir = temp("twice");
    let first = StoreSet::open(&dir, KEY).expect("a set");
    let descriptors = descriptors_under(&dir);
    assert!(
        descriptors > 0,
        "the census found no descriptor under {}",
        dir.display()
    );
    let second = StoreSet::open(&dir, KEY).expect("the same set");
    assert!(
        Arc::ptr_eq(&first, &second),
        "the second open built a second set"
    );
    assert_eq!(
        descriptors_under(&dir),
        descriptors,
        "the second open took another descriptor"
    );
}

/// The project file's schema is usable: a per-session row needs no `session` row, which is
/// `shared.db`'s, while the keys between the project's own tables still refuse a missing parent.
#[test]
fn a_project_file_takes_its_own_rows_and_keeps_its_own_keys() {
    let dir = temp("usable");
    let set = StoreSet::open(&dir, KEY).expect("a set");
    let writer = set.writer(StoreFile::Project);
    writer
        .run(|conn| {
            conn.execute(
                "INSERT INTO todo (session_id, todos_json, updated_ms) VALUES ('s1', '[]', 1)",
                [],
            )?;
            Ok(())
        })
        .expect("a per-session row in the project file");
    let seen: i64 = set
        .project()
        .connection()
        .query_row("SELECT COUNT(*) FROM todo", [], |row| row.get(0))
        .expect("a read on the store's own connection");
    assert_eq!(
        seen, 1,
        "the writer's row is not in the file the reader reads"
    );

    let orphan = writer
        .run(|conn| {
            conn.execute(
                "INSERT INTO transcript_item
                   (transcript_id, seq, item_id, kind, item_json, tok_offset, tok_len, h_k, tokens,
                    created_at)
                 VALUES ('no-such-transcript', 0, 'i1', 'user', '{}', 0, 1, ?1, ?2, 1)",
                params![vec![0u8; 32], vec![0u8; 4]],
            )?;
            Ok(())
        })
        .expect_err("a transcript_item under a transcript this file does not have");
    assert!(orphan.to_string().contains("FOREIGN KEY"), "{orphan}");
}

/// The splitter sees every statement the schema is built from. One form it could not name would be
/// dropped from both files by `schema_sql`, and a table would be missing with nothing said.
#[test]
fn every_statement_the_schema_is_built_from_names_its_table() {
    let mut unnamed = Vec::new();
    let mut statements = 0;
    for batch in split::batches() {
        for statement in split::statements(batch) {
            statements += 1;
            if split::table_of(statement).is_none() {
                unnamed.push(statement.lines().next().unwrap_or_default().to_string());
            }
        }
    }
    assert!(statements > 30, "only {statements} statements were split");
    assert!(unnamed.is_empty(), "{unnamed:#?}");
}

/// A key names a file under `projects/`, so one that could walk out of it is refused, and refused
/// before anything is created.
#[test]
fn a_key_that_is_not_a_name_is_refused() {
    let dir = temp("keys");
    for key in ["", "..", "../x", "a/b", "not-hex"] {
        let refused = StoreSet::open(&dir, key)
            .err()
            .unwrap_or_else(|| panic!("{key:?} was taken as a project key"));
        assert!(
            refused.to_string().contains("project key"),
            "{key}: {refused}"
        );
    }
    assert_eq!(
        std::fs::read_dir(&dir).expect("the directory").count(),
        0,
        "a refused key created something"
    );
}
/// One handle over both files routes each call by `place_of`: index rows land in `shared.db`, a
/// session's own state in the project file, without the caller saying which.
#[test]
fn a_handles_call_lands_in_the_file_its_table_is_assigned() {
    let dir = temp("routes");
    let set = Store::open_set(&dir, KEY).expect("a set's handle");
    set.put_session(&super::SessionRecord {
        id: "s1".into(),
        title: Some("one".into()),
        model_id: "m".into(),
        dialect_sha: "d".into(),
        workspace_root: "/tmp".into(),
        owner: "op".into(),
        approvers: Vec::new(),
        role: None,
        parent_session_id: None,
    })
    .expect("a session row");
    // A foreign key to `session` would refuse this row in a file that has no index; the project
    // file drops those keys for this reason, so the row lands.
    set.put_todos("s1", &[]).expect("a todo row");
    let count = |table: &str, path: &Path| -> i64 {
        Connection::open(path)
            .expect("a connection of the test's own")
            .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
            .unwrap_or_else(|e| panic!("counting {table} in {}: {e}", path.display()))
    };
    let shared = dir.join(split::SHARED_FILE);
    let project = dir.join(split::PROJECTS_DIR).join(format!("{KEY}.db"));
    assert_eq!(
        count("session", &shared),
        1,
        "the index is the shared file's"
    );
    assert_eq!(
        count("todo", &project),
        1,
        "a session's board is its project file's"
    );
    assert!(
        !tables_in_file(&shared).iter().any(|t| t == "todo"),
        "shared.db holds no project table at all"
    );
    assert!(
        !tables_in_file(&project).iter().any(|t| t == "session"),
        "and the project file holds no index"
    );
    assert!(set.is_set(), "the handle knows it is a set's");

    // And a single-file store has one connection for everything: the routing decides nothing.
    let one = Store::open(&dir.join("one.db")).expect("one file");
    one.put_session(&super::SessionRecord {
        id: "s2".into(),
        title: None,
        model_id: "m".into(),
        dialect_sha: "d".into(),
        workspace_root: "/tmp".into(),
        owner: "op".into(),
        approvers: Vec::new(),
        role: None,
        parent_session_id: None,
    })
    .expect("a session row");
    one.put_todos("s2", &[]).expect("a todo row");
    assert!(
        !one.is_set() && count("todo", &dir.join("one.db")) == 1,
        "a single-file store holds every table, so nothing is routed"
    );
}

/// No door creates a set's file beside `sessions.db`: a daemon that opened `shared.db` by path
/// made a full-schema file there, and every door after it took the box for split.
#[test]
fn no_set_file_is_created_beside_the_legacy_store() {
    let dir = temp("beside-legacy");
    Store::open(&dir.join(split::LEGACY_FILE)).expect("the pre-split store");
    let shared = dir.join(split::SHARED_FILE);
    let project = dir.join(split::PROJECTS_DIR).join(format!("{KEY}.db"));
    std::fs::create_dir_all(project.parent().unwrap()).unwrap();
    for path in [&shared, &project] {
        let refused = Store::open(path).err().expect("refused");
        assert!(
            refused.to_string().contains("letibot-migrate-split"),
            "the refusal names the command that splits it: {refused}"
        );
        assert!(
            !path.exists(),
            "the refused open created {}",
            path.display()
        );
    }
    // A file already there opens: the migration reads its own copy back before the rename.
    Connection::open(&shared).expect("made by hand");
    Store::open(&shared).expect("an existing file opens");
}

/// A split directory gains a `sessions.db` when a process from before the split opens its old
/// path; a new folder's project file is still created beside it.
#[test]
fn a_stray_sessions_db_in_a_split_directory_does_not_stop_a_new_project() {
    let dir = temp("stray-legacy");
    Store::open_set(&dir, "aaaaaaaaaaaa").expect("the split set");
    Store::open(&dir.join(split::LEGACY_FILE)).expect("a stray made after the split");
    let fresh = Store::open_set(&dir, KEY).expect("a new folder's project file");
    assert!(fresh.is_set());
    assert!(
        dir.join(split::PROJECTS_DIR)
            .join(format!("{KEY}.db"))
            .is_file()
    );
}

/// The archive columns ride the `session` row, so they are the SHARED file's - and the set's own
/// listing reads them out of the index, because the project file holds no session row at all.
#[test]
fn an_archived_session_in_a_set_is_the_shared_files_row() {
    let dir = temp("archive");
    let set = Store::open_set(&dir, KEY).expect("a set's handle");
    set.put_session(&super::SessionRecord {
        id: "s1".into(),
        title: Some("one".into()),
        model_id: "m".into(),
        dialect_sha: "d".into(),
        workspace_root: "/tmp".into(),
        owner: "op".into(),
        approvers: Vec::new(),
        role: None,
        parent_session_id: None,
    })
    .expect("a session row");
    set.set_archived("s1", true, Some("done"))
        .expect("the archive is the index's write");

    let shared = dir.join(split::SHARED_FILE);
    let archived: Option<i64> = Connection::open(&shared)
        .expect("a connection of the test's own")
        .query_row("SELECT archived_ms FROM session WHERE id = 's1'", [], |r| {
            r.get(0)
        })
        .expect("the column is in the shared file");
    assert!(archived.is_some(), "the stamp landed in shared.db");

    assert!(
        set.list_sessions().expect("a listing").is_empty(),
        "the set's default listing leaves it out"
    );
    let rows = set
        .list_sessions_archived(super::Archived::Any)
        .expect("any");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].archived_reason.as_deref(), Some("done"));
}

/// A newer build's additive migration leaves the floor where it was, and an older daemon still
/// opens both files: a digest in a long-running daemon must not stop at the store.
#[test]
fn a_newer_set_under_the_floor_opens() {
    let dir = temp("newer-floor");
    let newer = SCHEMA_VERSION + 1;
    {
        let set = StoreSet::open(&dir, KEY).expect("a set");
        for file in [StoreFile::Shared, StoreFile::Project] {
            let conn = Connection::open(set.path(file)).expect("a file");
            conn.execute("UPDATE schema_version SET version = ?1", params![newer])
                .expect("a newer stamp");
        }
    }
    split::open_handle(&dir, KEY, true).expect("a daemon's door opens a newer set under the floor");
    split::open_handle(&dir, KEY, false).expect("a reader's door opens it too");
}

/// A set an older build wrote is migrated file by file, and each arm touches only the file that
/// holds its table: `session` is the shared file's, `queued_prompt` the project file's.
#[test]
fn an_older_set_migrates_both_files() {
    let dir = temp("older");
    let paths = {
        let set = StoreSet::open(&dir, KEY).expect("a set");
        [set.path(StoreFile::Shared), set.path(StoreFile::Project)]
    };
    // Back to v44: drop what v45 and v46 added.
    let shared = Connection::open(&paths[0]).expect("shared");
    shared
        .execute_batch(
            "DROP INDEX session_live_name;
             ALTER TABLE session DROP COLUMN archived_ms;
             ALTER TABLE session DROP COLUMN archived_reason;
             UPDATE schema_version SET version = 44;",
        )
        .expect("a v44 shared file");
    drop(shared);
    let project = Connection::open(&paths[1]).expect("project");
    project
        .execute_batch(
            "ALTER TABLE queued_prompt DROP COLUMN context_json;
             UPDATE schema_version SET version = 44;",
        )
        .expect("a v44 project file");
    drop(project);

    split::open_handle(&dir, KEY, true).expect("an older set opens and migrates");
    for path in &paths {
        let v: i64 = Connection::open(path)
            .unwrap()
            .query_row("SELECT version FROM schema_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(v, SCHEMA_VERSION, "{} was not migrated", path.display());
    }
    let has = |path: &Path, sql: &str| {
        Connection::open(path)
            .unwrap()
            .prepare(sql)
            .and_then(|mut st| st.exists([]))
            .unwrap()
    };
    assert!(has(
        &paths[0],
        "SELECT 1 FROM pragma_table_info('session') WHERE name = 'archived_ms'"
    ));
    assert!(has(
        &paths[1],
        "SELECT 1 FROM pragma_table_info('queued_prompt') WHERE name = 'context_json'"
    ));
    // And v48's three tables went to the shared file alone: the project file holds no `session`,
    // so the arm that creates them skips it rather than making tables its file does not own.
    for table in ["owner", "holding", "reap_event"] {
        assert!(
            has(
                &paths[0],
                &format!("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = '{table}'")
            ),
            "{table} is missing from the shared file"
        );
        assert!(
            !has(
                &paths[1],
                &format!("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = '{table}'")
            ),
            "{table} was created in the project file, which does not hold it"
        );
    }
}

/// Every read of a project table goes to the project file. One that took the shared connection
/// failed with "no such table" on a split set, and restart restore lost a job's context to it.
#[test]
fn a_project_tables_read_finds_what_its_write_put() {
    let dir = temp("project-reads");
    let set = Store::open_set(&dir, KEY).expect("a set's handle");
    set.put_job_context(
        "s1",
        &super::JobContext {
            handle: "j7".into(),
            slug: Some("gate".into()),
            cwd: "/w".into(),
            instance: "d-1-2-0".into(),
            started_ms: 5,
        },
    )
    .unwrap();
    let ctx = set.job_context("s1", "j7").expect("job_context reads");
    assert_eq!(ctx.map(|c| c.instance).as_deref(), Some("d-1-2-0"));

    set.put_process(&super::ProcessRecord::starting("s1", "j7", None, 42))
        .unwrap();
    let p = set.process("s1", "j7").expect("process reads");
    assert_eq!(p.map(|p| p.pid), Some(42));

    set.set_session_mode("s1", "allow-all", None).unwrap();
    let m = set.session_mode("s1").expect("session_mode reads");
    assert_eq!(m.map(|m| m.0).as_deref(), Some("allow-all"));

    set.set_session_marks("s1", "{}").unwrap();
    let marks = set.session_marks("s1").expect("session_marks reads");
    assert_eq!(marks.as_deref(), Some("{}"));

    set.put_citations("s1", "h", "[]", 1).unwrap();
    let cites = set.citations("s1", "h").expect("citations reads");
    assert_eq!(cites.as_deref(), Some("[]"));

    set.put_recall_units(&[super::RecallUnit {
        unit: "u1".into(),
        session: "s1".into(),
        title: "t".into(),
        at_ms: 1,
        text: "words".into(),
    }])
    .unwrap();
    assert_eq!(set.recall_units(10).expect("recall_units reads").len(), 1);
    assert_eq!(
        set.recall_pending("m", 10)
            .expect("recall_pending reads")
            .len(),
        1
    );
    set.put_recall_vectors("m", &[("u1".into(), vec![1.0])], 2)
        .unwrap();
    assert_eq!(
        set.recall_vectors("m").expect("recall_vectors reads").len(),
        1
    );
}

/// A file holding tables and no version row is what a kill between a schema and its stamp leaves,
/// not a fresh store. Read as fresh, every opener would write the whole schema into whichever file
/// it is on, and `shared.db` would gain project tables it must never hold.
#[test]
fn two_openers_racing_migrate_create_no_stray_tables() {
    let dir = temp("half-stamped");
    let set = StoreSet::open(&dir, KEY).expect("a set");
    let shared = set.path(StoreFile::Shared);
    drop(set);
    Connection::open(&shared)
        .expect("a connection to the shared file")
        .execute("DELETE FROM schema_version", [])
        .expect("an unstamped shared file");
    assert!(
        !tables_in_file(&shared).is_empty(),
        "the fixture has no tables, so it is not the state this test is about"
    );

    // A connection of its own per opener, as two processes would have: `Store::open` answers this
    // process's one connection per file, and the race is between processes.
    let opens: Vec<_> = (0..2)
        .map(|_| {
            let path = shared.clone();
            std::thread::spawn(move || Store::open_private(&path))
        })
        .collect();
    let outcomes: Vec<_> = opens.into_iter().map(|h| h.join().unwrap()).collect();

    let stray: Vec<String> = tables_in_file(&shared)
        .into_iter()
        .filter(|table| place_of(table) == Some(Place::Project))
        .collect();
    assert!(
        stray.is_empty(),
        "shared.db gained project tables from a file with no version: {stray:?}"
    );
    for outcome in &outcomes {
        let why = outcome
            .as_ref()
            .err()
            .map(|e| e.to_string())
            .unwrap_or_else(|| "it opened".into());
        assert!(
            outcome.is_err(),
            "a file with tables and no version was read as a fresh store: {why}"
        );
        assert!(
            why.contains("no schema version"),
            "the refusal does not say what is wrong with the file: {why}"
        );
    }
}

/// A session created on a set records its project key, and a set made before the index had the
/// column gains it and claims the sessions whose history is in its project file: a reader with only
/// the index finds a session's file by that key.
#[test]
fn a_sets_session_records_its_project_key_and_an_unkeyed_one_is_claimed() {
    let dir = temp("session-key");
    let rec = |id: &str| super::SessionRecord {
        id: id.into(),
        title: None,
        model_id: "m".into(),
        dialect_sha: "d".into(),
        workspace_root: "/tmp".into(),
        owner: "op".into(),
        approvers: Vec::new(),
        role: None,
        parent_session_id: None,
    };
    let shared = dir.join(split::SHARED_FILE);
    let key_of = |id: &str| -> Option<String> {
        Connection::open(&shared)
            .unwrap()
            .query_row("SELECT project FROM session WHERE id = ?1", [id], |r| {
                r.get(0)
            })
            .unwrap()
    };
    {
        let set = Store::open_set(&dir, KEY).expect("a set");
        set.put_session(&rec("s-new")).expect("a session row");
        set.put_transcript("s-old#t0", "s-old", "p").ok();
    }
    assert_eq!(
        key_of("s-new").as_deref(),
        Some(KEY),
        "a new row records its key"
    );

    // A row written before the key was recorded, with its history in this set's project file.
    {
        let c = Connection::open(&shared).unwrap();
        c.execute_batch("INSERT INTO session (id, model_id, dialect_sha, workspace_root, owner, approvers_json, created_at) VALUES ('s-old', 'm', 'd', '/tmp', 'op', '[]', 1)").unwrap();
        let p = Connection::open(dir.join(split::PROJECTS_DIR).join(format!("{KEY}.db"))).unwrap();
        p.execute_batch("PRAGMA foreign_keys = OFF; INSERT OR IGNORE INTO transcript (id, session_id, stable_prefix_id, created_at) VALUES ('s-old#t0', 's-old', 'p', 1)").unwrap();
    }
    assert_eq!(key_of("s-old"), None);
    drop(Store::open_set(&dir, KEY).expect("the daemon's open again"));
    assert_eq!(
        key_of("s-old").as_deref(),
        Some(KEY),
        "the daemon claimed it"
    );
}

/// The index answers which project file a session's history is in, by the ID alone - the answer a
/// caller that has never seen a folder needs, and the one `letibot migrate` was deriving from a
/// hash instead. An unknown id, a value that names nothing, and an index written before the column
/// all answer *nothing recorded* rather than an error.
#[test]
fn the_index_answers_which_project_file_a_session_is_in() {
    let dir = temp("session-project");
    let set = Store::open_set(&dir, KEY).expect("a set");
    set.put_session(&super::SessionRecord {
        id: "s-here".into(),
        title: None,
        model_id: "m".into(),
        dialect_sha: "d".into(),
        workspace_root: "/w/anywhere".into(),
        owner: "op".into(),
        approvers: Vec::new(),
        role: None,
        parent_session_id: None,
    })
    .expect("a session row");
    assert_eq!(
        set.session_project("s-here").unwrap().as_deref(),
        Some(KEY),
        "the id's own row names its file"
    );
    assert_eq!(
        set.session_project("s-absent").unwrap(),
        None,
        "an id this store does not hold is not an error"
    );

    // A row whose key was never recorded answers the same way. `open_reader`, not the set's own
    // handle: reopening the set claims an unkeyed row into its project file, which is its job.
    Connection::open(dir.join(split::SHARED_FILE))
        .expect("the index")
        .execute("UPDATE session SET project = '' WHERE id = 's-here'", [])
        .unwrap();
    let shared = Store::open_reader(&dir.join(split::SHARED_FILE)).expect("a reader on the index");
    assert_eq!(
        shared.session_project("s-here").unwrap(),
        None,
        "an empty key is nothing recorded"
    );
    drop(shared);

    // An index written before the column: the reader's answer is None, not `no such column`.
    let old = dir.join("old.db");
    {
        let c = Connection::open(&old).expect("a file");
        c.execute_batch("CREATE TABLE session (id TEXT PRIMARY KEY, workspace_root TEXT); INSERT INTO session VALUES ('s-old', '/w');")
            .unwrap();
    }
    let before = Store::open_reader(&old).expect("a reader on the old file");
    assert_eq!(
        before.session_project("s-old").unwrap(),
        None,
        "a store written before the column answers nothing recorded"
    );
}

/// An import files the session in the project file its rows ACTUALLY landed in. A transfer carries
/// the key of the store the session came from, and a row left naming that file is a session whose
/// history a reader of this set cannot find - which is the same failure `letibot migrate` had from
/// the other direction. Both paths record the destination's key: a fresh import, and the catch-up
/// over a copy this store already holds.
#[test]
fn an_import_files_the_session_where_its_rows_landed() {
    let from_key = "111111111111";
    let to_key = "222222222222";
    let from_dir = temp("filed-from");
    {
        let from = Store::open_set(&from_dir, from_key).expect("the store it came from");
        from.put_session(&super::SessionRecord {
            id: "s-1".into(),
            title: None,
            model_id: "m".into(),
            dialect_sha: "d".into(),
            workspace_root: "/here".into(),
            owner: "op".into(),
            approvers: Vec::new(),
            role: None,
            parent_session_id: None,
        })
        .expect("a session row");
        from.put_transcript("t1", "s-1", "p").ok();
        assert_eq!(
            from.session_project("s-1").unwrap().as_deref(),
            Some(from_key)
        );
    }
    let transfer = Store::open_set_existing(&from_dir, from_key)
        .expect("the store it came from")
        .export_session("s-1")
        .expect("a transfer");

    let into = super::ImportInto {
        workspace: "/there".into(),
    };
    let to_dir = temp("filed-to");
    let to = Store::open_set(&to_dir, to_key).expect("the destination set");
    to.import_session(&transfer, &into).expect("the import");
    assert_eq!(
        to.session_project("s-1").unwrap().as_deref(),
        Some(to_key),
        "the row names the file the rows are in, not the one they came from"
    );

    // And the catch-up path: the same file arriving over a copy marked as living elsewhere.
    to.set_lives_on("s-1", Some("away")).expect("the marker");
    let again = to.import_session(&transfer, &into).expect("the catch-up");
    assert!(again.caught_up, "this is the round trip's path");
    assert_eq!(
        to.session_project("s-1").unwrap().as_deref(),
        Some(to_key),
        "the carried key does not survive a catch-up either"
    );
}

/// A transfer out of a split store carries `session.project`, and a single-file store has never
/// had that column: it is the split that added it, and `all_schema_sql` (the DDL a single file is
/// created from) has no part of it. The refusal has to name the FILE it opened and the column it
/// lacks, because the file is what the operator can change. It said `the destination build is not
/// the build that wrote the file` on 2026-12-16 for two boxes at ONE commit (mac1 #4664, to
/// arangodb1), and the operator spent the report looking for a version mismatch that did not exist.
#[test]
fn an_import_into_a_single_file_store_names_the_file_and_the_column() {
    let from = temp("single-column-from");
    {
        let set = Store::open_set(&from, KEY).expect("the store it came from");
        set.put_session(&super::SessionRecord {
            id: "s-1".into(),
            title: None,
            model_id: "m".into(),
            dialect_sha: "d".into(),
            workspace_root: "/here".into(),
            owner: "op".into(),
            approvers: Vec::new(),
            role: None,
            parent_session_id: None,
        })
        .expect("a session row");
    }
    let transfer = Store::open_set_existing(&from, KEY)
        .expect("the store it came from")
        .export_session("s-1")
        .expect("a transfer");
    let session = transfer.table("session").expect("the session table");
    assert!(
        session.columns.iter().any(|c| c == "project"),
        "the premise, measured: a split store's row carries the column, got {:?}",
        session.columns
    );

    let dir = temp("single-column-into");
    let file = dir.join(split::LEGACY_FILE);
    let single = Store::open(&file).expect("a single-file store");
    let columns: Vec<String> = {
        let c = Connection::open(&file).expect("a connection of the test's own");
        let mut st = c
            .prepare("SELECT name FROM pragma_table_info('session')")
            .expect("a statement");
        st.query_map([], |r| r.get::<_, String>(0))
            .expect("the columns")
            .filter_map(std::result::Result::ok)
            .collect()
    };
    assert!(
        !columns.iter().any(|c| c == "project"),
        "a single-file store has no `project` column to import into, got {columns:?}"
    );

    let why = single
        .import_session(
            &transfer,
            &super::ImportInto {
                workspace: "/there".into(),
            },
        )
        .expect_err("the store cannot hold the row the file describes");
    let why = why.to_string();
    assert!(
        why.contains(&file.display().to_string()),
        "the refusal names the store file it opened: {why}"
    );
    assert!(
        why.contains("project"),
        "and the column that is missing: {why}"
    );
    assert!(
        !why.contains("not the build that wrote"),
        "it does not blame a build for a file's schema: {why}"
    );
    assert!(
        why.contains("Nothing was imported"),
        "and it says so: {why}"
    );
    assert_eq!(
        single.session("s-1").unwrap(),
        None,
        "a refused import writes nothing"
    );
}

/// A set opened at a project file that is not there holds the session's ROW (the index is shared)
/// and none of its history. An export of that is a conversation with nothing in it, which is the
/// failure a wrong project key produces, so the set names the file it is missing instead of
/// answering an empty transfer or a `no such table`.
#[test]
fn a_set_without_its_project_file_refuses_to_export_a_session_it_cannot_read() {
    let dir = temp("export-no-project");
    let missing = "bbbbbbbbbbbb";
    {
        let set = Store::open_set(&dir, KEY).expect("a set");
        set.put_session(&super::SessionRecord {
            id: "s-1".into(),
            title: None,
            model_id: "m".into(),
            dialect_sha: "d".into(),
            workspace_root: "/here".into(),
            owner: "op".into(),
            approvers: Vec::new(),
            role: None,
            parent_session_id: None,
        })
        .expect("a session row");
        set.put_transcript("t1", "s-1", "p").ok();
    }
    let wrong = Store::open_set_existing(&dir, missing).expect("a set at a key with no file");
    assert!(wrong.is_set(), "a set whose file is missing is still a set");
    assert!(
        wrong.session("s-1").unwrap().is_some(),
        "the row is in the shared index, which is why the silence was read as a conversation"
    );
    let why = wrong
        .export_session("s-1")
        .expect_err("no project file, no export")
        .to_string();
    assert!(why.contains(missing), "names the key: {why}");
    assert!(why.contains("project file"), "{why}");
    assert!(
        !dir.join(split::PROJECTS_DIR)
            .join(format!("{missing}.db"))
            .exists(),
        "the refusal creates nothing in the set"
    );
}
