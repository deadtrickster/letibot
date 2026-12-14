//! A resumed session opens the project file its own index row records. A session a seat started
//! records the key of the daemon that created it - a folder inside a repository hashes to itself
//! while its repository hashes to another - so a daemon started in that folder by its hash opened
//! an empty file and the resume died `store: not found: transcript …`. The folder's hash is what a
//! session with no recorded project opens, which is every new one, and is pinned here too.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

mod support;

use support::stub::{answer_probe, is_probe, read_request};

/// A fake provider on a loopback port. Every round is prose, so one turn ends the run.
struct Fake {
    url: String,
    rounds: Arc<AtomicUsize>,
}

impl Fake {
    fn rounds(&self) -> usize {
        self.rounds.load(Ordering::SeqCst)
    }

    fn serve() -> Fake {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("a loopback port");
        let url = format!(
            "http://127.0.0.1:{}/v1/chat/completions",
            listener.local_addr().unwrap().port()
        );
        let rounds = Arc::new(AtomicUsize::new(0));
        let seen = Arc::clone(&rounds);
        std::thread::spawn(move || {
            for conn in listener.incoming() {
                let Ok(mut conn) = conn else { continue };
                let (line, body) = read_request(conn.try_clone().expect("clone the socket"));
                // The prefill watch's own `GET /metrics.json` is no round: answered, not counted.
                if is_probe(&line, &body) {
                    let _ = answer_probe(conn);
                    continue;
                }
                seen.fetch_add(1, Ordering::SeqCst);
                let mut body = String::new();
                for frame in [
                    serde_json::json!({"choices":[{"delta":{"content":"done"}}]}),
                    serde_json::json!({"choices":[{"delta":{},"finish_reason":"stop"}]}),
                ] {
                    body.push_str(&format!("data: {frame}\n\n"));
                }
                body.push_str("data: [DONE]\n\n");
                let _ = conn.write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\
                         Content-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    )
                    .as_bytes(),
                );
                let _ = conn.write_all(body.as_bytes());
                let _ = conn.flush();
            }
        });
        Fake { url, rounds }
    }
}

/// A data directory, a "repository" and the folder inside it a daemon is started for: the two
/// hashes are different keys, which is the whole setup.
struct Fixture {
    dir: PathBuf,
    data: PathBuf,
    /// The folder the daemon serves - `repo/planner-loop`'s stand-in.
    ws: PathBuf,
    /// The project the session's rows are recorded under: the repository's key, which is not the
    /// folder's.
    key: String,
    /// The key the folder hashes to, which is what a resume used to open.
    folder_key: String,
}

impl Fixture {
    fn new(tag: &str) -> Fixture {
        static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = N.fetch_add(1, Ordering::Relaxed);
        let made = std::env::temp_dir().join(format!("ltb-{tag}-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&made);
        std::fs::create_dir_all(&made).expect("the fixture root");
        // Canonical, because a project key is a hash of the path's SPELLING: the launcher passes
        // `pwd -P` and a process's own cwd is already resolved (`/tmp` is `/private/tmp` here), so
        // a fixture holding the unwound spelling would measure a key nobody ever computes.
        let dir = std::fs::canonicalize(&made).expect("the fixture root resolves");
        let repo = dir.join("repo");
        let ws = repo.join("planner-loop");
        let data = dir.join("data");
        for d in [
            &ws,
            &data,
            &dir.join("home/logs"),
            &dir.join("config/letibot"),
        ] {
            std::fs::create_dir_all(d).expect("a fixture directory");
        }
        let kw = |p: &Path| letibot_tokencore::migrate_split::project_key(&p.to_string_lossy());
        Fixture {
            key: kw(&repo),
            folder_key: kw(&ws),
            dir,
            data,
            ws,
        }
    }

    fn project_file(&self, key: &str) -> PathBuf {
        self.data.join("projects").join(format!("{key}.db"))
    }

    /// `providers.toml` naming the fake, so no request leaves loopback.
    fn point_the_door_at(&self, fake: &Fake) {
        let config = self.dir.join("config/letibot");
        std::fs::write(
            config.join("providers.toml"),
            format!(
                "# crates/harnessd/tests/resume_project.rs — a fake on loopback.\n\
                 [deepseek]\nkey = \"sk-not-used\"\nurl = \"{}\"\n",
                fake.url
            ),
        )
        .expect("providers.toml");
        std::fs::write(config.join("permission.json"), "{}\n").expect("permission.json");
    }

    /// `harnessd` as the launcher runs it, one turn and out. `extra` is what a case is about.
    fn run(&self, session: &str, extra: &[&str]) -> Run {
        let socket = self.dir.join(format!("{session}.sock"));
        let mut cmd = letibot_testenv::command(env!("CARGO_BIN_EXE_harnessd"));
        cmd.arg("--socket")
            .arg(&socket)
            .arg("--store")
            .arg(&self.data)
            .arg("--workspace")
            .arg(&self.ws)
            .arg("--session")
            .arg(session)
            .arg("--role")
            .arg("leticode")
            .arg("--provider")
            .arg("deepseek");
        for a in extra {
            cmd.arg(a);
        }
        cmd.arg("--prompt")
            .arg("hello")
            // A bridge that spawns a daemon does not `cd` first: the daemon's cwd is the caller's
            // and its FOLDER is `--workspace`, so a fixture that stood in the workspace would not
            // measure which of the two the store key follows.
            .current_dir(&self.dir)
            .env("HOME", self.dir.join("home"))
            .env("XDG_CONFIG_HOME", self.dir.join("config"))
            .env("XDG_DATA_HOME", self.dir.join("xdg-data"))
            .env("XDG_RUNTIME_DIR", &self.dir)
            .env("LETIBOT_NOTES_REPO", self.dir.join("home/notes"))
            .env("LETIBOT_LOGS_ROOT", self.dir.join("home/logs"))
            .env("LETIBOT_LANDING_ROOT", self.dir.join("home/landing"))
            .env_remove("LETIBOT_STORE")
            .env_remove("LETIBOT_MODE")
            .env_remove("LETIBOT_MODEL")
            .env_remove("LETIBOT_VOCAB")
            .env_remove("LETIBOT_PROJECT")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        let child = cmd.spawn().expect("harnessd starts");
        let out = child.wait_with_output().expect("the run ends");
        Run {
            code: out.status.code(),
            said: format!(
                "{}\n--- stderr ---\n{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            ),
        }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

struct Run {
    code: Option<i32>,
    /// Both streams: a resume's notes are on stderr and a slash verb's answer on stdout.
    said: String,
}

/// The store's own answer to which project file holds a session - the question the test is about,
/// read straight from the index rather than from the daemon that was supposed to obey it.
fn recorded_project(fixture: &Fixture, session: &str) -> Option<String> {
    let set =
        letibot_tokencore::store::Store::open_set_existing(&fixture.data, &fixture.folder_key)
            .ok()?;
    let key: Option<String> = set
        .connection_of("session")
        .query_row(
            "SELECT project FROM session WHERE id = ?1",
            [session],
            |r| r.get(0),
        )
        .ok()
        .flatten();
    key
}

const WHEN: &str = "2026-12-12T18:45:54Z";

#[test]
fn a_session_whose_rows_are_under_another_key_resumes_by_id() {
    let fake = Fake::serve();
    let fixture = Fixture::new("resume-project-id");
    fixture.point_the_door_at(&fake);
    assert_ne!(
        fixture.key, fixture.folder_key,
        "the fixture is the bug: two keys, one folder"
    );
    // The session is created the way a seat creates one - in the project file its daemon serves,
    // which here is the repository's (`--project`, the workaround a person uses by hand).
    let first = fixture.run("s-1797000000000000001", &["--project", &fixture.key]);
    assert_eq!(
        first.code,
        Some(0),
        "the first run writes the rows: {}",
        first.said
    );
    assert_eq!(
        recorded_project(&fixture, "s-1797000000000000001").as_deref(),
        Some(fixture.key.as_str()),
        "the index records the key the rows are in"
    );

    // The resume: no `--project`, which is what `--continue` and the launcher pass. The folder
    // hashes to another key, and its file has no transcript in it.
    let again = fixture.run("s-1797000000000000001", &[]);
    assert_eq!(again.code, Some(0), "the resume opens: {}", again.said);
    assert!(
        again.said.contains("RESUMED"),
        "the session came back rather than starting fresh: {}",
        again.said
    );
    assert!(
        !again.said.contains("not found"),
        "the transcript was not found: {}",
        again.said
    );
    assert!(
        again.said.contains(&fixture.key) && again.said.contains(&fixture.folder_key),
        "the run says which project it opened and what the folder hashed to: {}",
        again.said
    );
    assert_eq!(
        fake.rounds(),
        2,
        "one turn from each run, so the resumed one reached the model"
    );
    assert!(
        !fixture.project_file(&fixture.folder_key).is_file(),
        "the folder's own project file is never created for a session that records another"
    );
}

#[test]
fn a_session_with_no_recorded_project_opens_the_folders_own() {
    let fake = Fake::serve();
    let fixture = Fixture::new("resume-project-fresh");
    fixture.point_the_door_at(&fake);
    // A session nothing has recorded yet - the case the folder's hash is for.
    let fresh = fixture.run("s-1797000000000000002", &[]);
    assert_eq!(fresh.code, Some(0), "a new session opens: {}", fresh.said);
    assert!(
        fixture.project_file(&fixture.folder_key).is_file(),
        "a new session's rows are in the folder's own project file"
    );
    assert_eq!(
        recorded_project(&fixture, "s-1797000000000000002").as_deref(),
        Some(fixture.folder_key.as_str())
    );
}

#[test]
fn a_new_session_opens_the_project_file_its_folders_rows_recorded() {
    let fake = Fake::serve();
    let fixture = Fixture::new("resume-project-folder");
    fixture.point_the_door_at(&fake);
    assert_ne!(
        fixture.key, fixture.folder_key,
        "the fixture is the case: a folder whose rows are under another key"
    );
    // The folder's existing session, in the repository's key - what a daemon whose cwd was the
    // repository wrote before `store_key` followed `--workspace`.
    let first = fixture.run("s-1797000000000000004", &["--project", &fixture.key]);
    assert_eq!(first.code, Some(0), "the first run: {}", first.said);
    // The project's own point, in the file those rows are in.
    let set = letibot_tokencore::store::Store::open_set_existing(&fixture.data, &fixture.key)
        .expect("the recorded key's set");
    set.set_project_mode(&fixture.ws.to_string_lossy(), "allow-all", Some(WHEN))
        .expect("the project's own row");

    // A NEW session in that folder: no row of its own to follow, and the folder hashes to a key
    // whose file does not exist. The rows above are the record of where this folder's project is.
    let fresh = fixture.run("s-1797000000000000005", &[]);
    assert_eq!(fresh.code, Some(0), "a new session opens: {}", fresh.said);
    assert_eq!(
        recorded_project(&fixture, "s-1797000000000000005").as_deref(),
        Some(fixture.key.as_str()),
        "the new session's rows are in the file the folder's rows are in: {}",
        fresh.said
    );
    assert!(
        !fixture.project_file(&fixture.folder_key).is_file(),
        "the folder's own hash opened an empty file beside them: {}",
        fresh.said
    );
    // The point the project was put at comes back, which is what a fresh file lost: a project's
    // `allow-all` set before the change silently reverted to the default.
    assert!(
        fresh.said.contains("because you said so on") && fresh.said.contains(WHEN),
        "the project's own point is read from the file the rows are in: {}",
        fresh.said
    );
}

#[test]
fn a_resumed_session_opens_the_point_it_recorded_and_not_the_one_on_the_command_line() {
    let fake = Fake::serve();
    let fixture = Fixture::new("resume-project-mode");
    fixture.point_the_door_at(&fake);
    // Created at `writes allowed`, which is the argv a start carries.
    let first = fixture.run(
        "s-1797000000000000003",
        &["--project", &fixture.key, "--mode", "writes-allowed"],
    );
    assert_eq!(first.code, Some(0), "the first run: {}", first.said);
    // The operator then moves it to allow-all, in the file its rows are in.
    let set = letibot_tokencore::store::Store::open_set_existing(&fixture.data, &fixture.key)
        .expect("the recorded key's set");
    set.set_session_mode("s-1797000000000000003", "allow-all", Some(WHEN))
        .expect("the session's own row");
    set.confirm_session_allow_all("s-1797000000000000003", WHEN)
        .expect("the consent beside it");

    // The resume still carries the argv's `--mode writes-allowed`: the recorded point wins.
    let again = fixture.run("s-1797000000000000003", &["--mode", "writes-allowed"]);
    assert_eq!(again.code, Some(0), "the resume opens: {}", again.said);
    assert!(
        again.said.contains("because you said so on") && again.said.contains(WHEN),
        "the recorded allow-all is the point, disclosed with its consent: {}",
        again.said
    );
    assert!(
        !again.said.contains("`allow-all` from the command line"),
        "the argv's point did not apply: {}",
        again.said
    );
}
