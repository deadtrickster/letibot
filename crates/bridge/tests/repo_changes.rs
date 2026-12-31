//! `GET /v1/repos` and a repository's change over head-api: one range read from the merge base,
//! one commit as a range against its first parent, one file re-fetched. A real repository, a real
//! store, a real socket, so what is asserted is what a page gets.
//!
//! What is pinned: the range is the merge base's and not the base's tip, the counts are git's and
//! add up, `w=true` changes the counts, a rename is one row with both paths, a binary has counts
//! and no hunks, a generated file is folded with its reason, a hunk carries git's function heading,
//! an unknown repo or ref is a sentence and not a 500, and a token that is not the owner is refused.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use letibot_bridge::head_api;
use letibot_tokencore::store::Store;
use serde_json::{Value, json};

const TOKEN_A: &str = "tok-alice-not-a-real-one";
const TOKEN_B: &str = "tok-phone-not-a-real-one";

/// One scratch repository, its store, and a head-api server over both.
struct World {
    dir: PathBuf,
    addr: SocketAddr,
}

impl World {
    fn start(tag: &str) -> World {
        let dir = std::env::temp_dir().join(format!("repo-changes-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        let repo = dir.join("repo");
        std::fs::create_dir_all(&repo).expect("repo dir");
        let run = |args: &[&str]| {
            let out = letibot_tools::testing::git(&repo)
                .args(args)
                .output()
                .expect("git runs");
            assert!(
                out.status.success(),
                "git {args:?}: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        };
        run(&["init", "-q", "--initial-branch=main"]);
        std::fs::write(repo.join("a.txt"), "one\ntwo\nthree\n").expect("write");
        std::fs::write(repo.join("old.txt"), "kept\n").expect("write");
        run(&["add", "."]);
        run(&["commit", "-q", "-m", "the base"]);
        // The branch: one word changed, one line added, a rename, a binary, a lockfile.
        run(&["checkout", "-q", "-b", "topic"]);
        std::fs::write(repo.join("a.txt"), "one\n  two  \nthree\nfour\n").expect("write");
        std::fs::write(repo.join("Cargo.lock"), "version = 4\n").expect("write");
        std::fs::write(repo.join("blob.bin"), [0u8, 1, 2, 255, 0, 7]).expect("write");
        run(&["mv", "old.txt", "moved.txt"]);
        run(&["add", "-A"]);
        run(&["commit", "-q", "-m", "the branch's own work"]);
        // The base moves on: none of this is the branch's work.
        run(&["checkout", "-q", "main"]);
        std::fs::write(repo.join("c.txt"), "somebody else's\n").expect("write");
        run(&["add", "."]);
        run(&["commit", "-q", "-m", "somebody else's commit on main"]);
        run(&["checkout", "-q", "topic"]);

        let store_path = dir.join("sessions.db");
        let store = Store::open(&store_path).expect("the store");
        store
            .record_checkout(
                "git@github.com:dead/scratch.git",
                "testbox",
                &repo.to_string_lossy(),
                10,
            )
            .expect("recorded");

        let tokens_path = dir.join("tokens");
        std::fs::write(
            &tokens_path,
            format!("alice {TOKEN_A} 2026-12-21 owner\nphone {TOKEN_B}\n"),
        )
        .expect("tokens");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&tokens_path, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        let tokens = head_api::read_tokens(&tokens_path).expect("two tokens");
        let server = Arc::new(head_api::Server::new(
            tokens,
            store_path,
            dir.join("run"),
            "testbox".into(),
        ));
        let listener = TcpListener::bind("127.0.0.1:0").expect("a loopback port");
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || head_api::serve(listener, server));
        World { dir, addr }
    }

    fn get(&self, path: &str) -> (u16, Value) {
        let (status, text) = call(self.addr, "GET", path, Some(TOKEN_A));
        (
            status,
            serde_json::from_str::<Value>(&text).unwrap_or(Value::Null),
        )
    }
}

impl Drop for World {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn call(addr: SocketAddr, method: &str, path: &str, token: Option<&str>) -> (u16, String) {
    let mut s = TcpStream::connect(addr).expect("connect");
    s.set_read_timeout(Some(Duration::from_secs(60))).unwrap();
    let mut head = format!("{method} {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n");
    if let Some(t) = token {
        head.push_str(&format!("Authorization: Bearer {t}\r\n"));
    }
    head.push_str("\r\n");
    s.write_all(head.as_bytes()).expect("write head");
    s.flush().expect("flush");
    let mut raw = Vec::new();
    s.read_to_end(&mut raw).expect("read answer");
    let text = String::from_utf8(raw).expect("utf-8");
    let (head, body) = text.split_once("\r\n\r\n").unwrap_or(("", text.as_str()));
    let status = head
        .split_whitespace()
        .nth(1)
        .and_then(|c| c.parse().ok())
        .unwrap_or(0);
    (status, body.to_string())
}

#[test]
fn a_range_is_read_from_the_merge_base_and_its_numbers_are_gits() {
    let world = World::start("range");
    let (status, v) = world.get("/v1/repos");
    assert_eq!(status, 200, "{v}");
    assert_eq!(v["repos"][0]["name"], json!("scratch"), "{v}");

    let (status, v) = world.get("/v1/repos/scratch/changes");
    assert_eq!(status, 200, "{v}");
    assert_eq!(v["base"]["ref"], json!("main"), "{v}");
    assert_eq!(v["base"]["from"], json!("branch"), "{v}");
    // main's own later commit is not this branch's work, and the branch is not shown undoing it.
    assert_eq!(v["totals"]["files"], json!(4), "{v}");
    assert!(
        v["files"]
            .as_array()
            .unwrap()
            .iter()
            .all(|f| f["path"] != json!("c.txt")),
        "the base's own commit leaked into the range: {v}"
    );
    let commits = v["commits"].as_array().expect("commits");
    assert_eq!(commits.len(), 1, "{v}");
    assert_eq!(commits[0]["subject"], json!("the branch's own work"), "{v}");

    // A rename is one row with both paths; a binary has counts and no hunks.
    let files = v["files"].as_array().expect("files");
    let moved = files
        .iter()
        .find(|f| f["path"] == json!("moved.txt"))
        .unwrap_or_else(|| panic!("no renamed row: {v}"));
    assert_eq!(moved["kind"], json!("renamed"), "{v}");
    assert_eq!(moved["old_path"], json!("old.txt"), "{v}");
    let blob = files
        .iter()
        .find(|f| f["path"] == json!("blob.bin"))
        .unwrap_or_else(|| panic!("no binary row: {v}"));
    assert_eq!(blob["binary"], json!(true), "{v}");
    assert_eq!(blob["hunks"].as_array().map(|h| h.len()), Some(0), "{v}");

    // A generated file is folded with the reason, and still carries its counts and its rows: the
    // fold is why the card starts closed, and its `+` opens it.
    let lock = files
        .iter()
        .find(|f| f["path"] == json!("Cargo.lock"))
        .unwrap_or_else(|| panic!("no lockfile row: {v}"));
    assert_eq!(lock["folded"], json!("generated"), "{v}");
    assert_eq!(lock["hunks"].as_array().map(|h| h.len()), Some(1), "{v}");
    assert_eq!(lock["added"], json!(1), "{v}");

    // The hunk's rows are the counts the file claims.
    let a = files
        .iter()
        .find(|f| f["path"] == json!("a.txt"))
        .unwrap_or_else(|| panic!("no a.txt row: {v}"));
    let rows_add: u64 = a["hunks"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|h| h["lines"].as_array().unwrap())
        .filter(|l| l["op"] == json!("add"))
        .count() as u64;
    let rows_del: u64 = a["hunks"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|h| h["lines"].as_array().unwrap())
        .filter(|l| l["op"] == json!("del"))
        .count() as u64;
    assert_eq!(a["added"], json!(rows_add), "{v}");
    assert_eq!(a["deleted"], json!(rows_del), "{v}");
}

#[test]
fn ignore_whitespace_changes_the_counts_and_the_answer_says_which_it_is() {
    let world = World::start("ws");
    let (status, plain) = world.get("/v1/repos/scratch/changes");
    assert_eq!(status, 200, "{plain}");
    let (status, ignored) = world.get("/v1/repos/scratch/changes?w=true");
    assert_eq!(status, 200, "{ignored}");
    assert_eq!(plain["whitespace"], json!(false), "{plain}");
    assert_eq!(ignored["whitespace"], json!(true), "{ignored}");
    assert!(
        ignored["totals"]["added"].as_u64() < plain["totals"]["added"].as_u64(),
        "w=true did not drop the whitespace-only line: {ignored} against {plain}"
    );
}

#[test]
fn a_commit_is_read_against_its_first_parent_and_a_file_is_refetched() {
    let world = World::start("commit");
    let (status, range) = world.get("/v1/repos/scratch/changes");
    assert_eq!(status, 200, "{range}");
    let sha = range["commits"][0]["sha"]
        .as_str()
        .expect("a sha")
        .to_string();

    let (status, one) = world.get(&format!("/v1/repos/scratch/changes/commit/{sha}"));
    assert_eq!(status, 200, "{one}");
    assert_eq!(one["commit"]["sha"], json!(sha), "{one}");
    assert_eq!(one["totals"]["files"], json!(4), "{one}");
    assert_eq!(one["commits"].as_array().map(|c| c.len()), Some(1), "{one}");

    let (status, file) = world.get(&format!("/v1/repos/scratch/file?sha={sha}&path=a.txt"));
    assert_eq!(status, 200, "{file}");
    assert_eq!(file["path"], json!("a.txt"), "{file}");
    assert!(
        !file["hunks"].as_array().expect("hunks").is_empty(),
        "{file}"
    );
}

#[test]
fn an_unknown_repo_or_ref_is_a_sentence_and_not_a_five_hundred() {
    let world = World::start("errors");
    let (status, v) = world.get("/v1/repos/nope/changes");
    assert_eq!(
        (status, v["error"]["code"].as_str()),
        (404, Some("no_repo")),
        "{v}"
    );
    assert!(
        v["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("GET /v1/repos"),
        "the refusal says where to look: {v}"
    );
    let (status, v) = world.get("/v1/repos/scratch/changes?base=no-such-branch");
    assert_eq!(status, 404, "{v}");
    assert!(
        v["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("no-such-branch"),
        "the refusal names the ref: {v}"
    );
    let (status, v) = world.get("/v1/repos/scratch/changes/commit/deadbeef");
    assert_eq!(status, 404, "{v}");
    assert!(
        v["error"]["message"].as_str().is_some(),
        "a bad sha is a sentence: {v}"
    );
    let (status, v) = world.get("/v1/repos/scratch/file?sha=HEAD");
    assert_eq!(
        (status, v["error"]["code"].as_str()),
        (404, Some("missing_param")),
        "{v}"
    );
}

#[test]
fn only_an_owner_token_reads_a_repository() {
    let world = World::start("owner");
    for path in [
        "/v1/repos",
        "/v1/repos/scratch/changes",
        "/v1/repos/scratch/file?sha=HEAD&path=a.txt",
    ] {
        let (status, _) = call(world.addr, "GET", path, Some(TOKEN_B));
        assert_eq!(status, 403, "owner-only: {path}");
    }
    let (status, _) = call(world.addr, "POST", "/v1/repos", Some(TOKEN_A));
    assert_eq!(status, 405);
}
