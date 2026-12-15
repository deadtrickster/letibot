//! `letibot-test-changes BASE [HEAD]`: the tests `BASE..HEAD` deletes, renames or rewrites, one
//! per record, on stdout. It is the gate's front on `letibot_tools::testchange` - the review queue
//! calls the same library in-process, so the two cannot disagree about what a changed test is.
//!
//! Exit status: `0` nothing flagged, `3` the change touches tests that already existed, `2` it
//! could not be read. `2` is never `0`: a detector that could not read the diff has not passed the
//! branch.

use std::path::PathBuf;
use std::process::exit;

use letibot_tools::testchange::{self, Found, TestChangeKind};

const USAGE: &str = "usage: letibot-test-changes [--json] [--repo DIR] BASE [HEAD]";

/// Nothing flagged, and nothing unreadable.
const OK: i32 = 0;
/// The change deletes, renames or rewrites a test: a landing needs a verdict on each one.
const FLAGGED: i32 = 3;
/// The detector could not read what it was asked about, so it judged nothing.
const CANNOT: i32 = 2;

fn main() {
    let mut json = false;
    let mut repo = PathBuf::from(".");
    let mut revs: Vec<String> = Vec::new();
    let mut args = std::env::args().skip(1).peekable();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--json" => json = true,
            "--repo" => match args.next() {
                Some(dir) => repo = PathBuf::from(dir),
                None => fail("--repo names no directory"),
            },
            "-h" | "--help" => {
                println!("{USAGE}");
                exit(OK);
            }
            other if other.starts_with('-') && other.len() > 1 => {
                fail(&format!("`{other}` is not a flag this takes"));
            }
            other => revs.push(other.to_string()),
        }
    }
    if revs.is_empty() || revs.len() > 2 {
        fail(USAGE);
    }
    let base = revs[0].clone();
    let head = revs.get(1).cloned().unwrap_or_else(|| "HEAD".into());
    let found = match testchange::detect(&repo, &base, &head) {
        Ok(found) => found,
        Err(why) => fail(&why),
    };
    if json {
        print_json(&found);
    } else {
        print_text(&found);
    }
    if !found.unreadable.is_empty() {
        exit(CANNOT);
    }
    exit(if found.changes.is_empty() {
        OK
    } else {
        FLAGGED
    });
}

fn fail(why: &str) -> ! {
    eprintln!("letibot-test-changes: {why}");
    exit(CANNOT)
}

/// One JSON object per line: the flags, then the files that could not be read, then the count. A
/// reader that wants a verdict reads the last line, not the absence of records.
fn print_json(found: &Found) {
    for c in &found.changes {
        let line = serde_json::json!({
            "kind": c.kind.as_str(),
            "path": c.path,
            "name": c.name,
            // The key a review answer is keyed on, spelled the way the reviewer sees it.
            "id": c.id(),
            "old": c.old,
            "new": c.new,
            "moved_to": c.moved_to,
        });
        println!("{line}");
    }
    for path in &found.unreadable {
        println!("{}", serde_json::json!({ "unreadable": path }));
    }
    println!(
        "{}",
        serde_json::json!({"flagged": found.changes.len(), "unreadable": found.unreadable.len()})
    );
}

fn print_text(found: &Found) {
    for c in &found.changes {
        let moved = match c.kind {
            TestChangeKind::Renamed => format!(" -> {}", c.moved_to),
            _ => String::new(),
        };
        println!("{}  {}{}", c.kind.as_str(), c.id(), moved);
        if !c.old.is_empty() {
            println!("  --- was");
            indented(&c.old);
        }
        if !c.new.is_empty() {
            println!("  --- now");
            indented(&c.new);
        }
    }
    for path in &found.unreadable {
        println!("unreadable  {path}");
    }
    println!(
        "flagged {} unreadable {}",
        found.changes.len(),
        found.unreadable.len()
    );
}

fn indented(text: &str) {
    for line in text.split('\n') {
        println!("    {line}");
    }
}
