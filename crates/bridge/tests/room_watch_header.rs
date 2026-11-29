//! The header a watched line is drawn with, on the side the BRIDGE renders: a channel row that
//! reached this seat by its own watch says which watch, and never `passing by` - a reader told
//! "passing by" stays quiet on exactly the line it asked for.

use serde_json::json;

fn a_message(via: serde_json::Value) -> serde_json::Value {
    json!({
        "seq": 3010,
        "ts": 1,
        "room": "host",
        "author": "s-talk",
        "kind": "session",
        "to": null,
        "thread": null,
        "refs": [],
        "attachments": [],
        "text": "serenedb retriage: #3010 #3013 #3014",
        "via": via,
    })
}

#[test]
fn a_watched_row_names_its_watch_and_is_not_passing_by() {
    let m = a_message(json!(["serenedb"]));
    // The room flags the wake; the header still says why.
    let woke = letibot_bridge::rooms::delivered(&m, true);
    assert!(woke.contains("watch: serenedb"), "{woke}");
    assert!(!woke.contains("passing by"), "{woke}");
    // A folded line is not a wake and is still not passing by: the burst is a rate limit on the
    // wake, never a claim that the line was somebody else's.
    let folded = letibot_bridge::rooms::delivered(&m, false);
    assert!(folded.contains("watch: serenedb"), "{folded}");
    assert!(!folded.contains("passing by"), "{folded}");
    // The count a folded match carries is part of the clause, so ten matches read as one burst.
    let counted = a_message(json!(["serenedb (10 in this burst)"]));
    assert!(
        letibot_bridge::rooms::delivered(&counted, false).contains("serenedb (10 in this burst)")
    );
    // Two watches on one line are two clauses, and the default watch is one of them.
    let both = a_message(json!(["serenedb", "driver"]));
    let line = letibot_bridge::rooms::delivered(&both, false);
    assert!(line.contains("watch: serenedb, driver"), "{line}");
}

#[test]
fn a_line_reached_by_nothing_says_so_as_it_always_did() {
    // The same message with no watch: an unaddressed post is `passing by`, exactly as before -
    // this change adds a clause and takes none away.
    let plain = a_message(json!([]));
    let line = letibot_bridge::rooms::delivered(&plain, false);
    assert!(line.contains("passing by"), "{line}");
    assert!(!line.contains("watch:"), "{line}");
    // And an addressed one says neither.
    let named = letibot_bridge::rooms::delivered(&plain, true);
    assert!(!named.contains("passing by"), "{named}");
    assert!(!named.contains("watch:"), "{named}");
}
