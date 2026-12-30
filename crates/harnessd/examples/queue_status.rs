//! Measure the `queue` status shapes against a store, counting lines on the box's own rows:
//! `<workspace>` seats the session for the default scope and `[name]` asks for the third shape.
//!
//! ```sh
//! cargo run --offline -p letibot-harnessd --example queue_status -- <store.db> <workspace> [name]
//! ```

use std::path::PathBuf;

use letibot_harnessd::mergequeue::desk::{SessionQueue, status};
use letibot_sessionlog::registry::Registry;
use letibot_tokencore::store::Store;
use letibot_tools::builtins::queue::QueueDesk;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (Some(store), Some(workspace)) = (args.first(), args.get(1)) else {
        eprintln!("usage: queue_status <store.db> <workspace> [name]");
        std::process::exit(2);
    };
    // Through the constructor: its store field is private, so a literal cannot name every field.
    let desk = SessionQueue::new(
        PathBuf::from(store),
        "s-measure".into(),
        PathBuf::from(workspace),
        Registry::new(),
    );
    let named = args.get(2).map(String::as_str);
    for (what, all, repo) in [
        ("status", false, None),
        ("status all", true, None),
        ("status repository", false, named),
    ] {
        if what == "status repository" && repo.is_none() {
            continue;
        }
        match desk.status(all, repo) {
            Ok(said) => println!(
                "===== {what}{} — {} line(s) =====\n{said}",
                repo.map(|r| format!(" ({r})")).unwrap_or_default(),
                said.lines().count()
            ),
            Err(why) => println!("===== {what} — refused =====\n{why}"),
        }
    }
    // And the answer this replaces: every repository, every open or parked row, in full.
    match Store::open(&PathBuf::from(store))
        .map_err(|e| e.to_string())
        .and_then(|s| status(&s, None))
    {
        Ok(said) => println!(
            "===== the whole box in full, as `status` printed before this change — {} line(s) \
             =====\n{said}",
            said.lines().count()
        ),
        Err(why) => println!("===== the whole box in full — refused =====\n{why}"),
    }
}
