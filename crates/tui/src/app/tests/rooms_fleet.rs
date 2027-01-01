//! The `fleet` row in the `/rooms` channel list, and the frames the vetting sheet is shot from.
//!
//! The drawing did not change for this row: `channels()` already turns every room the daemon lists
//! that is not `host` or a dm into a channel, and the fleet arrives as one more such row. So the
//! before frame and the after frame are the SAME build answering two coordinator replies - the
//! list without the row and the list with it. That is the whole of what the operator gets: one
//! more line in the channel column, not a new kind of screen.

use super::*;
use crate::app::rooms::{ALL_DMS, RoomsView};
use serde_json::{Value, json};

const PROJECT: &str = super::rooms::PROJECT;

/// The sizes the vetting sheet carries: a wide terminal and the narrow one, both at the height a
/// `/rooms` view is usually given.
const SIZES: [(usize, usize); 2] = [(120, 36), (80, 24)];

fn room(id: &str, kind: &str, members: u64, last_seq: u64, unread: u64) -> Value {
    json!({"id": id, "kind": kind, "project": "", "members": members,
           "last_seq": last_seq, "unread": unread})
}

/// The `rooms` answer, with and without the row protocol twenty adds. The order is the server's:
/// a session's own project room leads nothing, `host` is first and `fleet` comes last.
fn rooms_answer(with_fleet: bool) -> Value {
    let mut rows = vec![
        room("host", "host", 3, 12, 0),
        room(PROJECT, "project", 4, 31, 2),
    ];
    if with_fleet {
        rows.push(room("fleet", "fleet", 5, 7, 1));
    }
    json!({"type": "rooms", "rows": rows})
}

/// The view open at `t` ms, the channel list answered and the host room's talk loaded. Colour is
/// on: the shot carries the rendition the head writes, and the count rides in the warning role.
fn view(with_fleet: bool) -> App {
    let mut a = super::rooms::opened(1_000);
    super::rooms::reply(&mut a, rooms_answer(with_fleet));
    super::rooms::reply(
        &mut a,
        json!({"type": "roster", "room": "host", "rows": [
            {"name": "s-a", "kind": "session", "connected": true, "project": "", "label": "db-fuzz"},
            {"name": "s-b", "kind": "session", "connected": true, "project": "", "label": ""},
            {"name": "cc@letibot", "kind": "external", "connected": true, "project": "", "label": ""}
        ]}),
    );
    super::rooms::reply(
        &mut a,
        super::rooms::history(
            "host",
            vec![
                super::rooms::msg(
                    1,
                    "host",
                    "s-a",
                    "session",
                    "the 4080 on xmg1 is off the bus",
                ),
                super::rooms::msg(2, "host", "s-b", "session", "re-enumerating the bus now"),
            ],
        ),
    );
    a.cfg.color = true;
    a
}

/// The channel column's keys, in the order they are drawn.
fn keys(a: &App) -> Vec<String> {
    a.rooms.channels().iter().map(RoomsView::key).collect()
}

/// The row the fleet is a channel by, and `host` still first: the listing puts a seat's own room
/// first, and for a session with a project that is the project room, not the fleet.
#[test]
fn the_fleet_row_is_one_more_channel_and_the_host_stays_first() {
    assert_eq!(
        keys(&view(false)),
        vec!["host", PROJECT, ALL_DMS],
        "without the row, the list is the two rooms and the dm view"
    );
    assert_eq!(
        keys(&view(true)),
        vec!["host", PROJECT, "fleet", ALL_DMS],
        "the fleet lands after the rooms and before `all dms`, which is always last"
    );
}

/// The row is drawn, with its unread count, at both widths: the column cuts long names and this
/// one is short, so it survives the 80-column cut whole.
#[test]
fn the_fleet_row_is_drawn_at_both_widths() {
    for (w, h) in SIZES {
        let rows = super::reflow::plain_of(&view(true).screen(w, h));
        assert!(
            rows.iter().any(|r| r.contains("fleet")),
            "{w}x{h} draws the fleet row:\n{}",
            rows.join("\n")
        );
        let before = super::reflow::plain_of(&view(false).screen(w, h));
        assert!(
            !before.iter().any(|r| r.contains("fleet")),
            "{w}x{h}: the same build without the row draws no fleet line:\n{}",
            before.join("\n")
        );
    }
}

/// The frames on disk for `scripts/tui-reflow-png.sh`: `TUI_ROOM_FLEET_SHOTS=<dir>` writes, per
/// size, one `before` (no fleet row) and one `after` (the row) as `.ansi`, `.txt` and `.html`.
/// The PNGs are the script's job - it sizes Chrome from the meta tag in each file - so a plain
/// `cargo test` run draws and writes nothing.
#[test]
fn write_the_fleet_room_frames() {
    let Some(dir) = std::env::var_os("TUI_ROOM_FLEET_SHOTS").map(std::path::PathBuf::from) else {
        return;
    };
    for (w, h) in SIZES {
        for (side, with_fleet) in [("before", false), ("after", true)] {
            let here = dir.join(format!("rooms-list-{w}x{h}"));
            std::fs::create_dir_all(&here).expect("the shot directory");
            let rows = view(with_fleet).screen(w, h);
            std::fs::write(
                here.join(format!("{side}.ansi")),
                format!("{}\n", rows.join("\n")),
            )
            .unwrap();
            std::fs::write(
                here.join(format!("{side}.txt")),
                format!("{}\n", super::reflow::plain_of(&rows).join("\n")),
            )
            .unwrap();
            std::fs::write(
                here.join(format!("{side}.html")),
                super::reflow_shot::page(&rows, w, h),
            )
            .unwrap();
        }
    }
}
