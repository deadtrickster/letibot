//! The seat's side of a known-issue pointer: a tool refusal whose code the operator's
//! `known-issues.toml` names says which row, on a line of its own, and an edit to that file reaches
//! the NEXT refusal — no bridge restart.
//!
//! One test per binary: the file's path is taken once per process, so the fixture's config dir has
//! to be in place before the first refusal looks.

use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

use letibot_bridge::head_api::known_issues::FILE_NAME;
use letibot_bridge::mcp;
use letibot_bridge::tools::Bridge;
use serde_json::{Value, json};

/// `tools/call` for `tool`, as one request line.
fn call(id: i64, tool: &str, args: Value) -> String {
    json!({
        "jsonrpc": "2.0", "id": id, "method": "tools/call",
        "params": { "name": tool, "arguments": args },
    })
    .to_string()
}

/// Feed one session in over stdio and hand back what it answered.
fn run(lines: &[String]) -> Vec<Value> {
    let input = lines.join("\n") + "\n";
    let mut out: Vec<u8> = Vec::new();
    mcp::serve(Cursor::new(input.into_bytes()), &mut out, &Bridge::new()).expect("serve");
    String::from_utf8(out)
        .expect("utf-8")
        .lines()
        .map(|l| serde_json::from_str(l).expect("every answer is one JSON line"))
        .collect()
}

/// The one answer's refusal text, asserting it is a refusal at all.
fn refused(answers: &[Value]) -> String {
    let r = &answers[0];
    assert_eq!(r["result"]["isError"], true, "{r}");
    r["result"]["content"][0]["text"]
        .as_str()
        .expect("a refusal is one text block")
        .to_string()
}

/// Write the operator's file, with an mtime that has never been this file's: the reload is decided
/// by the file moving, never by two writes landing inside one clock tick.
fn write_book(config: &Path, seq: u64, body: &str) {
    let dir = config.join("letibot");
    std::fs::create_dir_all(&dir).expect("the config dir");
    let at: PathBuf = dir.join(FILE_NAME);
    std::fs::write(&at, body).expect("the known-issues file");
    let f = std::fs::File::options().write(true).open(&at).unwrap();
    f.set_modified(UNIX_EPOCH + Duration::from_secs(1_800_000_000 + seq * 60))
        .unwrap();
}

/// `leticode_status` on a session this bridge does not hold: the `no_session` refusal, said by a
/// bridge with no daemon and no store to reach for, so the answer is the refusal and nothing else.
#[test]
fn a_refusal_names_its_row_and_the_next_edit_is_seen_without_a_restart() {
    let config = letibot_testenv::isolate().join("config");
    let ask = || run(&[call(1, "leticode_status", json!({ "session": "s-nope" }))]);

    // A file that names another code says nothing about THIS refusal: the match is the code, not
    // the neighbourhood of it.
    write_book(
        &config,
        1,
        "[[issue]]\ncode = \"no_store\"\nrow = \"R1\"\ntitle = \"the store is the daemon's file\"\n",
    );
    let said = refused(&ask());
    assert!(
        said.contains("no session `s-nope` is held by this bridge"),
        "{said}"
    );
    assert!(
        !said.contains("known issue"),
        "a refusal whose code is not listed gains no line: {said}"
    );

    // The same refusal in the same process, with its own code now listed: the refusal is what it
    // was, and the row is one more line at the end of it.
    write_book(
        &config,
        2,
        "[[issue]]\ncode = \"no_session\"\nrow = \"R716\"\ntitle = \
         \"holds are re-derived only by leticode_list\"\n",
    );
    let again = refused(&ask());
    assert!(
        again.starts_with(&said),
        "the refusal keeps its own words and gains a line: {again}"
    );
    assert_eq!(
        again.lines().last(),
        Some("known issue R716: holds are re-derived only by leticode_list"),
        "{again}"
    );
    assert_eq!(again.lines().count(), said.lines().count() + 1, "{again}");

    // And the row goes away when the line is struck from the file: the pointer is the file's, not
    // something this process remembers having said.
    write_book(&config, 3, "");
    assert_eq!(refused(&ask()), said, "the struck row is not said again");
}
