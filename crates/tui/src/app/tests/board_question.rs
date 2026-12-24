//! Another seat's board question on a session that is not its own: the operator's own session must
//! keep its composer, the question is one compact line that opens on demand, and the card, once
//! opened, says the question and its choices without the relay's paragraph.

use super::*;
use letibot_sessionlog::event::SubagentAsk;

const SEAT: &str = "lab2x1/cc-840cabc0-fdad-406e-9959-0ee09d541fb5";
const Q: &str = "Run the darwin q8-KV quality gate (for 4 x 256k per box) in a 01:00 window?";

/// The question as `harnessd::seat_asks::card` posts it, `n` of them.
fn seat_ask(a: &mut App, seq: u64, n: usize) {
    let mut e = testing::asked(
        &format!("seat-ask:{SEAT}:{n:016x}"),
        &if n == 0 {
            Q.to_string()
        } else {
            format!("question number {n} from another seat")
        },
        &["tonight", "later"],
        "",
    );
    if let SessionEvent::DecisionRequested {
        subagent,
        detail,
        because,
        ..
    } = &mut e
    {
        *subagent = Some(SubagentAsk {
            handle: SEAT.into(),
            task: "q8 KV gate for 4 x 256k darwin".into(),
            root: "s".into(),
            role: String::new(),
        });
        *detail = "its board row: q8 KV gate for 4 x 256k darwin - KL at 2k/32k/128k, needles \
                   64k/128k/250k, recall-test darwin arms"
            .into();
        *because = format!(
            "the Claude Code seat `{SEAT}` asks you on its board; a seat has no head of its own, \
             so the ask is here and the answer goes to its row"
        );
    }
    a.apply(ServerFrame::Event(env(seq, e)));
}

/// The operator's pane: a session with a conversation, eight seat questions relayed onto it,
/// remote control on and one disclosure counter moved.
pub(super) fn operator_pane() -> App {
    let mut a = app();
    a.apply(hello(
        "s",
        vec![brief("s", "artifacts", false)],
        Hub::new("s").snapshot(),
    ));
    for i in 0..30u64 {
        shell_row(
            &mut a,
            10 + 2 * i,
            &format!("a{i}"),
            "assistant",
            TranscriptItem::Assistant {
                text: format!("line {i} of the session's own conversation"),
                tool_calls: Vec::new(),
                truncated: false,
            },
        );
    }
    for n in 0..8 {
        seat_ask(&mut a, 200 + n as u64, n);
    }
    a.remote_control = true;
    a.dropped = 2;
    a.cfg.color = true;
    a
}

fn plain(a: &mut App, w: usize, h: usize) -> Vec<String> {
    super::reflow::plain_of(&a.screen(w, h))
}

/// Item 1: the session keeps its composer. No card is up, the composer has the keys, and a line
/// says how many seat questions wait and which key opens them.
#[test]
fn a_seat_question_never_takes_the_sessions_composer() {
    let mut a = operator_pane();
    assert!(a.open.is_empty(), "no card is in front: {:?}", a.open);
    let rows = plain(&mut a, 239, 68);
    let all = rows.join("\n");
    assert!(
        !all.contains(Q),
        "the question is not drawn as a card:\n{all}"
    );
    assert!(!all.contains("answering:"), "{all}");
    let notice: Vec<&String> = rows
        .iter()
        .filter(|r| r.contains("8 questions from other seats"))
        .collect();
    assert_eq!(notice.len(), 1, "one compact line:\n{all}");
    assert!(notice[0].contains("alt-h opens"), "{}", notice[0]);
    for c in "hello".chars() {
        a.key(Key::Char(c));
    }
    assert!(matches!(a.key(Key::Enter), Some(Action::Prompt(_))));
}

/// alt-h opens the oldest as the card with the keys; alt-h or Esc closes it back onto the line.
#[test]
fn alt_h_opens_a_seat_question_and_closes_it() {
    let mut a = operator_pane();
    a.key(Key::AltH);
    assert!(
        a.open
            .first()
            .is_some_and(|d| d.req_id.starts_with("seat-ask:"))
    );
    let all = plain(&mut a, 239, 68).join("\n");
    assert!(all.contains(Q), "{all}");
    assert!(
        all.contains("esc or alt-h hides it"),
        "the card names the key that hides it:\n{all}"
    );
    assert!(all.contains("7 more from other seats"), "{all}");
    a.key(Key::AltH);
    assert!(a.open.is_empty(), "alt-h put the card back");
    let all = plain(&mut a, 239, 68).join("\n");
    assert!(!all.contains(Q), "{all}");
    assert!(!all.contains("nothing is waiting on you"), "{all}");
    assert!(all.contains("8 questions from other seats"), "{all}");
    // Esc closes it the same way.
    a.key(Key::AltH);
    assert!(!a.open.is_empty());
    a.key(Key::Esc);
    assert!(a.open.is_empty(), "esc put the card back");
    assert_eq!(a.board_asks().count(), 8);
}

/// alt-a reaches it too when nothing of the session's own waits.
#[test]
fn alt_a_opens_a_seat_question() {
    let mut a = operator_pane();
    a.key(Key::AltA);
    assert!(
        a.open
            .first()
            .is_some_and(|d| d.req_id.starts_with("seat-ask:"))
    );
}

/// Answering an opened card answers the seat's question by its own id, and the next waits.
#[test]
fn an_opened_seat_question_answers_by_its_id() {
    let mut a = operator_pane();
    a.key(Key::AltH);
    let id = a.open[0].req_id.clone();
    let Some(Action::AnswerQuestion { req_id, .. }) = a.key(Key::Enter) else {
        panic!("enter answers the marked choice");
    };
    assert_eq!(req_id, id);
    assert_eq!(a.board_asks().count(), 7);
    assert!(a.open.is_empty(), "the next does not take the keyboard");
}

/// A new question flashes the line once, and never takes the keyboard.
#[test]
fn a_new_seat_question_flashes_the_line() {
    let mut a = operator_pane();
    a.now_ms = 10_000;
    seat_ask(&mut a, 300, 9);
    assert!(a.open.is_empty());
    assert!(a.board_flash_until > a.now_ms);
    let loud = a.board_line(239);
    a.now_ms += crate::ui::cards::decision::BOARD_FLASH_MS + 1;
    let quiet = a.board_line(239);
    assert_ne!(loud, quiet, "the flash ends");
    assert!(
        super::reflow::plain_of(&quiet)[0].contains("9 questions from other seats"),
        "{quiet:?}"
    );
}

/// A session's own question still takes the card at once.
#[test]
fn a_sessions_own_question_still_takes_the_card() {
    let mut a = operator_pane();
    a.apply(ServerFrame::Event(env(
        400,
        testing::asked("q1", "which branch?", &["main", "release"], ""),
    )));
    assert_eq!(a.open.first().map(|d| d.req_id.as_str()), Some("q1"));
    let all = plain(&mut a, 120, 40).join("\n");
    assert!(all.contains("which branch?"), "{all}");
}

/// Item 2: the relay's explanation is not on the card: no board-row line, no `because`, no
/// abstain hint line.
#[test]
fn a_seat_question_card_is_short() {
    let mut a = operator_pane();
    a.key(Key::AltA);
    let all = plain(&mut a, 239, 68).join("\n");
    assert!(!all.contains("its board row"), "{all}");
    assert!(!all.contains("a seat has no head of its own"), "{all}");
    assert!(!all.contains("to answer nothing"), "{all}");
    assert!(all.contains("tonight") && all.contains("later"), "{all}");
}

/// US-47: a sibling SESSION of this daemon asks by id (`seat-ask:s-…:…`), as a seat asks by its
/// handle. The card's header names it the way ctrl-s does - by its title - since `s-1798…` is not
/// what a person calls it; a seat's handle, which is no session this head knows, is left as it is.
#[test]
fn a_sibling_sessions_question_is_headed_by_the_sessions_name() {
    let mut a = app();
    a.apply(hello(
        "s",
        vec![
            brief("s", "read calc.py", false),
            brief("s-asker", "asker", false),
        ],
        Hub::new("s").snapshot(),
    ));
    let mut e = testing::asked(
        "seat-ask:s-asker:0000000000000001",
        "Round div results to 2 decimals, or leave them exact?",
        &["2 decimals", "leave them exact"],
        "",
    );
    if let SessionEvent::DecisionRequested { subagent, .. } = &mut e {
        *subagent = Some(SubagentAsk {
            handle: "s-asker".into(),
            task: "story-tui test: choose the default rounding for div".into(),
            root: "s".into(),
            role: String::new(),
        });
    }
    a.apply(ServerFrame::Event(env(500, e)));
    // It waits on the seat-questions line, and alt-h opens it as the card.
    let closed = plain(&mut a, 160, 40).join("\n");
    assert!(closed.contains("1 question from other seats"), "{closed}");
    a.key(Key::AltH);
    let all = plain(&mut a, 160, 40).join("\n");
    assert!(
        all.contains("board question from asker"),
        "named as ctrl-s names it: {all}"
    );
    assert!(!all.contains("s-asker"), "not by its id: {all}");
}

/// Item 3: the card's hint row is not repeated by the bar under it, at any height.
#[test]
fn the_card_hint_is_drawn_once_at_every_height() {
    for (w, h) in [(239, 68), (120, 40), (80, 24), (60, 20)] {
        let mut a = operator_pane();
        a.key(Key::AltA);
        let rows = plain(&mut a, w, h);
        let n = rows.iter().filter(|r| r.contains("enter answers")).count();
        assert!(
            n <= 1,
            "{w}x{h}: hint drawn {n} times:\n{}",
            rows.join("\n")
        );
    }
}

/// Item 4: no choice is drawn on the reply box's top border.
#[test]
fn the_choices_never_sit_on_the_reply_box_border() {
    for (w, h) in [(239, 68), (120, 40), (80, 24), (60, 20)] {
        let mut a = operator_pane();
        a.key(Key::AltA);
        let rows = plain(&mut a, w, h);
        for r in &rows {
            if r.contains("reply") && r.contains('─') {
                assert!(
                    !r.contains("later") && !r.contains("tonight"),
                    "{w}x{h}: a choice on the border: {r:?}\n{}",
                    rows.join("\n")
                );
            }
        }
    }
}

/// Item 5: remote control is a chip on the box edge, not a line of its own.
#[test]
fn remote_control_is_a_chip_not_a_line() {
    let mut a = operator_pane();
    let rows = plain(&mut a, 239, 68);
    let line: Vec<&String> = rows
        .iter()
        .filter(|r| r.contains("remote-control"))
        .collect();
    assert_eq!(line.len(), 1, "{}", rows.join("\n"));
    assert!(line[0].contains('─'), "on the box edge: {:?}", line[0]);
}

/// Item 6: the triangle says what moved.
#[test]
fn the_alarm_says_what_moved() {
    let mut a = operator_pane();
    let rows = plain(&mut a, 239, 68);
    let edge = rows.iter().find(|r| r.contains('⚠')).expect("the alarm");
    assert!(edge.contains("⚠ dropped · /status"), "{edge:?}");
}

/// The card names the seat that asked by the handle the room prints that seat by, never the raw
/// seat id the relay filed the question under: the roster's name for the seat when a row carries
/// it, else the short id at its box, the fallback the room itself draws a nickless seat with.
#[test]
fn the_board_card_names_the_seat_by_the_handle_the_room_prints() {
    let mut a = operator_pane();
    a.key(Key::AltA);
    let card = a.decision_lines(&a.open[0].clone(), 100).join("\n");
    assert!(
        card.contains("board question from …9d541fb5@lab2x1"),
        "{card}"
    );
    assert!(
        !card.contains(SEAT),
        "the raw seat id is not what a person reads: {card}"
    );
    super::rooms::reply(
        &mut a,
        serde_json::json!({"type": "roster", "room": "host", "rows": [
            {"name": "f36@lab2x1", "id": "cc@artifacts", "seat_id": SEAT,
             "kind": "external", "connected": true, "project": "", "label": ""}]}),
    );
    let card = a.decision_lines(&a.open[0].clone(), 100).join("\n");
    assert!(card.contains("board question from f36@lab2x1"), "{card}");
    assert!(
        !card.contains("…9d541fb5"),
        "the roster's handle replaces the fallback: {card}"
    );
}

/// The seats the queued room requests name, one per `roster` read of the host room.
fn host_rosters(a: &mut App) -> Vec<String> {
    a.take_actions()
        .into_iter()
        .filter_map(|x| match x {
            Action::RoomChat { op, .. } if op["type"] == "roster" && op["room"] == "host" => {
                Some(op.to_string())
            }
            _ => None,
        })
        .collect()
}

/// A board question names a seat this head holds no room row for, so the head asks the host room's
/// roster for the handle: once, and not again inside BOARD_ROSTER_MS. A seat the roster names ends
/// the asking for good.
#[test]
fn a_board_question_asks_the_room_how_its_seat_is_printed() {
    let mut a = operator_pane();
    a.now_ms = 1_000;
    a.rooms_poll();
    assert_eq!(
        host_rosters(&mut a).len(),
        1,
        "a question from an unnamed seat asks for the roster"
    );
    a.now_ms += 1;
    a.rooms_poll();
    assert!(
        host_rosters(&mut a).is_empty(),
        "one read holds the name for BOARD_ROSTER_MS"
    );
    a.now_ms += crate::app::waiting::BOARD_ROSTER_MS;
    a.rooms_poll();
    assert_eq!(
        host_rosters(&mut a).len(),
        1,
        "and asks again when it is up"
    );
    super::rooms::reply(
        &mut a,
        serde_json::json!({"type": "roster", "room": "host", "rows": [
            {"name": "f36@lab2x1", "id": "cc@artifacts", "seat_id": SEAT,
             "kind": "external", "connected": true, "project": "", "label": ""}]}),
    );
    a.now_ms += crate::app::waiting::BOARD_ROSTER_MS;
    a.rooms_poll();
    assert!(
        host_rosters(&mut a).is_empty(),
        "a seat the roster names is not asked for again"
    );
}

/// The frames for a person to look at: `TUI_BOARD_SHOTS=<dir>` writes the operator's pane at the
/// four sizes, closed and with the card opened, as `.html` for `scripts/tui-reflow-png.sh`, and
/// the opened card again once the roster has named the seat (`open-named-`).
#[test]
fn write_the_board_question_frames() {
    let Some(dir) = std::env::var_os("TUI_BOARD_SHOTS").map(std::path::PathBuf::from) else {
        return;
    };
    std::fs::create_dir_all(&dir).unwrap();
    let frame = |name: &str, a: &mut App, w: usize, h: usize| {
        let rows = a.screen(w, h);
        std::fs::write(
            dir.join(format!("{name}.html")),
            super::reflow_shot::page(&rows, w, h),
        )
        .unwrap();
        std::fs::write(
            dir.join(format!("{name}.txt")),
            super::reflow::plain_of(&rows).join("\n"),
        )
        .unwrap();
    };
    for (w, h) in [(239, 68), (120, 40), (80, 24), (60, 20)] {
        for open in [false, true] {
            let mut a = operator_pane();
            if open {
                a.key(Key::AltA);
            }
            let name = format!("{}-{w}x{h}", if open { "open" } else { "closed" });
            frame(&name, &mut a, w, h);
        }
        let mut a = operator_pane();
        a.key(Key::AltA);
        super::rooms::reply(
            &mut a,
            serde_json::json!({"type": "roster", "room": "host", "rows": [
                {"name": "f36@lab2x1", "id": "cc@artifacts", "seat_id": SEAT,
                 "kind": "external", "connected": true, "project": "", "label": ""}]}),
        );
        frame(&format!("open-named-{w}x{h}"), &mut a, w, h);
    }
}
