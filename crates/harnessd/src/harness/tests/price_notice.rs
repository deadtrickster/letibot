//! A door's published price window: the row a head draws, and the one warning each turn of it.
//!
//! The fixture's clock is `LimitClock`, the seam the tree already has for "what time is it", so a
//! boundary is crossed by moving the clock rather than by waiting for one.

use super::*;

/// 2026-12-03T00:00:00Z, a Thursday: deepseek publishes EXPENSIVE hours 01:00-04:00 and 06:00-10:00
/// UTC on weekdays (`crates/provider/data/pricing-windows.json`).
const THURSDAY: u64 = 1_796_256_000_000;
const H: u64 = 3_600_000;

fn scratch(tag: &str) -> std::path::PathBuf {
    let dir = letibot_sessionlog::testing::scratch_root().join(format!(
        "price-{tag}-{}-{}",
        std::process::id(),
        letibot_sessionlog::event::now_ms()
    ));
    std::fs::create_dir_all(&dir).expect("the scratch directory");
    dir
}

/// A session on `deepseek`, at `at`, on a clock the test moves.
fn on_deepseek(
    dir: &std::path::Path,
    at: u64,
) -> (
    Harness,
    std::sync::Arc<Hub>,
    std::sync::Arc<std::sync::atomic::AtomicU64>,
) {
    let mut cfg = Config::for_this_box(dir);
    cfg.session_id = "s-price".into();
    cfg.store = Some(dir.join("sessions.db"));
    cfg.provider = Some(crate::config::ProviderConfig {
        name: "deepseek".into(),
        model: Some("deepseek-flash".into()),
        api_key: Some("k".into()),
        thinking: false,
    });
    // The fixture's own file: with none named this session would follow the operator's, whose
    // path another test's `HOME` moves under it (#8055).
    cfg.providers_file = Some(fixture_providers(dir));
    let (clock, handle) = crate::config::LimitClock::fixed(at);
    cfg.limit_clock = clock;
    let parts = Parts::load(&cfg).expect("the byte vocabulary needs no file");
    let hub = Hub::new("s-price");
    let h = Harness::open(&parts, cfg, hub.clone()).expect("the session opens");
    (h, hub, handle)
}

/// The words of a `models.price` choice: what a head draws beside the model and in the picker.
fn price_words(now: u64, offset_s: i64, doors: &[&str]) -> Vec<String> {
    let doors: Vec<String> = doors.iter().map(|d| (*d).to_string()).collect();
    super::super::pricing::price_row(&doors, now, &|_| offset_s)
        .expect("a row for the doors named")
        .choices
}

/// The instants the daemon said this session's window turned, oldest first.
fn said(hub: &std::sync::Arc<Hub>) -> Vec<String> {
    hub.snapshot()
        .warnings
        .into_iter()
        .filter(|w| w.code == "price_window")
        .map(|w| w.detail)
        .collect()
}

/// The instant is drawn in the zone it is given - the box's own clock, not the record's UTC. Two
/// sides of one boundary, and an hour east of UTC on both.
#[test]
fn the_window_is_drawn_in_the_zone_it_is_given() {
    let six = THURSDAY + 6 * H;
    assert_eq!(
        price_words(six, 0, &["deepseek", "glm"]),
        ["deepseek 1 PEAK until 10:00", "glm 3 flat"],
        "the expensive window is the warning, and a door with no windows says flat"
    );
    assert_eq!(
        price_words(six, 3600, &["deepseek", "glm"])[0],
        "deepseek 1 PEAK until 11:00",
        "the same instant a zone east of UTC: the operator's clock, not the record's"
    );
    let ten = THURSDAY + 10 * H;
    assert_eq!(
        price_words(ten, 0, &["deepseek"])[0],
        "deepseek 0 off-peak -50% until 01:00",
        "the other side of the boundary, and the discount is the record's number"
    );
    assert_eq!(
        price_words(ten, 3600, &["deepseek"])[0],
        "deepseek 0 off-peak -50% until 02:00"
    );
}

/// A door the record says nothing about is `flat` - never a guessed default.
#[test]
fn a_door_with_no_windows_is_flat() {
    assert_eq!(
        price_words(THURSDAY + 2 * H, 0, &["glm", "local", "nobody"]),
        ["glm 3 flat", "local 3 flat", "nobody 3 flat"]
    );
}

/// The row a session actually publishes names the door IT is metered by, and the daemon's own server
/// beside it. That pair is what a head names a price from: `TurnStarted.model` is the bare alias
/// (`deepseek-flash`), so a head that read the segment itself found `local`'s `flat` in this very row
/// while `deepseek`'s window sat next to it.
#[test]
fn the_row_names_the_door_this_session_is_metered_by() {
    let dir = scratch("doors");
    let (h, _hub, _clock) = on_deepseek(&dir, THURSDAY + 6 * H);
    assert_eq!(
        h.price_door(),
        "deepseek",
        "the door is the session's provider"
    );
    let doors = super::super::pricing::doors_to_price(&h.price_door(), None);
    let named: Vec<&str> = doors.iter().map(String::as_str).collect();
    let words = price_words(THURSDAY + 6 * H, 0, &named);
    assert!(
        words.iter().any(|w| w == "deepseek 1 PEAK until 10:00"),
        "{words:?}"
    );
    assert!(
        words.iter().any(|w| w == "local 3 flat"),
        "the daemon's own server is always priced, and it is the row a bare alias used to find: {words:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// A session opened inside a window is not told it "started": the first look seeds, and each turn
/// after it is one warning - the crossing and back is two, and the same instant said twice is one.
#[test]
fn each_turn_of_the_window_is_said_once() {
    let dir = scratch("turns");
    let (h, hub, clock) = on_deepseek(&dir, THURSDAY + 6 * H);
    h.flush_price();
    assert!(
        said(&hub).is_empty(),
        "a session opened inside the expensive window was not told it started: {:?}",
        said(&hub)
    );
    // 10:00 UTC: the expensive hours end.
    clock.store(THURSDAY + 10 * H, std::sync::atomic::Ordering::SeqCst);
    h.flush_price();
    assert_eq!(said(&hub).len(), 1, "{:?}", said(&hub));
    assert!(
        said(&hub)[0].starts_with("deepseek: off-peak started -50% until "),
        "{:?}",
        said(&hub)
    );
    // The same instant again, and again: no second sentence.
    for _ in 0..3 {
        h.flush_price();
    }
    assert_eq!(said(&hub).len(), 1, "{:?}", said(&hub));
    // And back across the boundary the other way: 01:00 the next morning.
    clock.store(THURSDAY + 25 * H, std::sync::atomic::Ordering::SeqCst);
    h.flush_price();
    assert_eq!(said(&hub).len(), 2, "{:?}", said(&hub));
    assert!(
        said(&hub)[1].starts_with("deepseek: peak started until "),
        "{:?}",
        said(&hub)
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// The weekend's off-peak runs Friday 10:00 to Monday 01:00 - sixty-three hours, and a rendering
/// that names the weekday and then, on Sunday, only the hour. **One start, however the words move:**
/// the notice is keyed on the state, so the clock's own threshold is not a turn and does not announce
/// a start that happened a day and a half earlier. This is the count the brief asks for, across a
/// window longer than a day, on the branch's own record.
#[test]
fn a_weekend_is_said_once_however_its_words_are_rendered() {
    let dir = scratch("weekend");
    // Open in Thursday evening's off-peak, so the WEEKEND's start is one the session witnesses.
    let (h, hub, clock) = on_deepseek(&dir, THURSDAY + 20 * H);
    let at = |hours: u64| THURSDAY + hours * H;
    let step = |hours: u64| {
        clock.store(at(hours), std::sync::atomic::Ordering::SeqCst);
        h.flush_price();
    };
    step(20);
    assert!(
        said(&hub).is_empty(),
        "the first look seeds and says nothing"
    );
    // Friday's two expensive ranges: 01:00-04:00, then 06:00-10:00. Four true turns, and the last is
    // the one that opens the weekend, at 10:00 UTC.
    step(25);
    step(28);
    step(30);
    step(34);
    assert_eq!(said(&hub).len(), 4, "{:?}", said(&hub));
    let weekend = said(&hub).last().cloned().expect("the weekend's start");
    assert!(
        weekend.starts_with("deepseek: off-peak started -50% until "),
        "{weekend}"
    );
    // The end is over a day away, so the words name the DAY as well as the clock - whatever this
    // box's zone is. A plain clock here would be the rendering of a window about to close.
    let tail = weekend.rsplit(" until ").next().unwrap_or_default();
    assert!(
        tail.len() > "00:00".len(),
        "the weekend's end is named by its day: {weekend}"
    );
    // Now walk the weekend to Sunday 02:00, an hour at a time. The row's words change there, when the
    // end is under a day away; the window does not change at all.
    let mut rendered: std::collections::BTreeSet<String> = Default::default();
    for hours in 34..=74 {
        step(hours);
        rendered.insert(price_words(at(hours), 0, &["deepseek"])[0].clone());
    }
    assert!(
        rendered
            .iter()
            .any(|w| w == "deepseek 0 off-peak -50% until Mon 01:00")
            && rendered
                .iter()
                .any(|w| w == "deepseek 0 off-peak -50% until 01:00"),
        "the walk must cross the clock's own threshold, or it proves nothing: {rendered:?}"
    );
    assert_eq!(
        said(&hub).len(),
        4,
        "sixty-three hours of one window, and the words moving inside it is not a start: {:?}",
        said(&hub)
    );
    // And the turn that IS a turn, at Monday 01:00, is the fifth sentence.
    step(97);
    assert_eq!(said(&hub).len(), 5, "{:?}", said(&hub));
    assert!(
        said(&hub)
            .last()
            .is_some_and(|s| s.starts_with("deepseek: peak started until ")),
        "{:?}",
        said(&hub)
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// The court has a deadline to arm: the instant the answer next changes, which is what makes the
/// flip said while the session is idle. A door whose price is `flat` arms nothing and says nothing.
#[test]
fn the_session_arms_the_instant_its_window_turns() {
    let dir = scratch("arms");
    let (peak, _hub, _clock) = on_deepseek(&dir, THURSDAY + 2 * H);
    assert_eq!(
        peak.price_turns_at(),
        Some(THURSDAY + 4 * H),
        "the expensive hours end at 04:00 UTC"
    );
    let mut cfg = Config::for_this_box(&dir);
    cfg.session_id = "s-flat".into();
    cfg.store = Some(dir.join("sessions.db"));
    let parts = Parts::load(&cfg).expect("the byte vocabulary needs no file");
    let plain = Hub::new("s-flat");
    let flat = Harness::open(&parts, cfg, plain.clone()).expect("the session opens");
    assert_eq!(flat.price_door(), "local");
    assert_eq!(flat.price_turns_at(), None, "a flat door has no turn");
    flat.flush_price();
    assert!(
        said(&plain).is_empty(),
        "the local door says nothing: {:?}",
        said(&plain)
    );
    let _ = std::fs::remove_dir_all(&dir);
}
