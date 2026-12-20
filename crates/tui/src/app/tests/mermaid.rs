//! ```mermaid fences in an assistant reply: what the fence scanner finds, the picture card that
//! replaces a fence once the render service answers, the disk cache keyed by hash(source, theme,
//! width), the fallbacks that keep the source with one line saying why, and the raw-source popup a
//! click or Enter opens.
//!
//! No browser and no network: a test injects `a.mermaid.reader` (or pre-seeds the cache) and the
//! head's clock does the async swap exactly as it does against the real service.

use super::*;
use crate::app::mermaid::{cache_key, cache_path, width_px};
use crate::ui::transcript::mermaid::fences;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

/// The placeholder a kitty terminal replaces with a slice of the picture.
const PLACEHOLDER: char = '\u{10EEEE}';

fn unique_dir(tag: &str) -> std::path::PathBuf {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let d = std::env::temp_dir().join(format!(
        "lb-mermaid-{tag}-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn app_with_reply(text: &str) -> App {
    let mut a = app();
    a.apply(hello(
        "s",
        vec![brief("s", "one", false)],
        Hub::new("s").snapshot(),
    ));
    shell_row(
        &mut a,
        1,
        "s.0",
        "assistant",
        TranscriptItem::Assistant {
            text: text.to_string(),
            tool_calls: Vec::new(),
            truncated: false,
        },
    );
    a.mermaid.cache_dir = unique_dir("cache");
    a
}

/// A terminal that draws kitty placeholders, one frame drawn so `cfg.width` and `cfg.images` are
/// the frame's own.
fn with_pictures(a: &mut App) {
    a.set_proto(rano::term::Proto::Kitty);
    let _ = a.screen(100, 30);
}

fn configure(a: &mut App) {
    a.set_render_config(&leticode_config::RenderKeys {
        mermaid_url: Some("http://127.0.0.1:9/render".to_string()),
        mermaid_token_file: Some("/tmp/letibot-mermaid-test.token".to_string()),
    });
}

fn png_bytes(w: u32, h: u32) -> Vec<u8> {
    letibot_transcript::testing::png(w, h)
}

/// Drive the clock until the render in flight (or queued) has settled, with small sleeps because
/// the worker is a real thread.
fn settle(a: &mut App) {
    for _ in 0..400 {
        a.clock(1_000);
        if !a.mermaid_busy() {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    panic!("the mermaid render never settled");
}

fn placeholder_rows(screen: &[String]) -> Vec<usize> {
    screen
        .iter()
        .enumerate()
        .filter(|(_, l)| l.contains(PLACEHOLDER))
        .map(|(y, _)| y)
        .collect()
}

// --- fence detection ---------------------------------------------------------------

#[test]
fn a_plain_mermaid_fence_is_found_with_its_source() {
    let fs = fences("before\n```mermaid\ngraph TD\n  A-->B\n```\nafter\n");
    assert_eq!(fs.len(), 1);
    assert!(fs[0].closed);
    assert_eq!(fs[0].index, 0);
    assert_eq!(fs[0].source(), "graph TD\n  A-->B");
}

#[test]
fn an_indented_fence_and_a_tilde_fence_are_both_found() {
    let fs =
        fences("  ```mermaid\n  graph TD\n    A-->B\n  ```\n\n~~~mermaid\ngraph LR\nC-->D\n~~~\n");
    assert_eq!(fs.len(), 2, "{fs:?}");
    assert_eq!(fs[0].source(), "graph TD\n  A-->B");
    assert_eq!(fs[1].source(), "graph LR\nC-->D");
    assert!(fs.iter().all(|f| f.closed));
}

#[test]
fn a_mermaid_fence_nested_in_a_longer_outer_fence_is_content_not_a_diagram() {
    let text = "````markdown\n```mermaid\ngraph TD\nA-->B\n```\n````\n\n```mermaid\ngraph LR\nX-->Y\n```\n";
    let fs = fences(text);
    assert_eq!(fs.len(), 1, "only the real diagram: {fs:?}");
    assert_eq!(fs[0].source(), "graph LR\nX-->Y");
}

#[test]
fn a_mermaid_fence_in_a_quote_or_list_item_is_found() {
    let quoted = fences("> ```mermaid\n> graph TD\n> A-->B\n> ```\n");
    assert_eq!(quoted.len(), 1);
    assert_eq!(quoted[0].source(), "graph TD\nA-->B");

    let listed = fences("- item\n  ```mermaid\n  graph TD\n  A-->B\n  ```\n");
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].source(), "graph TD\nA-->B");
}

#[test]
fn several_fences_in_one_message_keep_document_order() {
    let fs =
        fences("```mermaid\none\n```\nprose\n```rust\nfn main() {}\n```\n```mermaid\ntwo\n```\n");
    assert_eq!(fs.len(), 2);
    assert_eq!(fs[0].index, 0);
    assert_eq!(fs[0].source(), "one");
    assert_eq!(fs[1].index, 1);
    assert_eq!(fs[1].source(), "two");
}

#[test]
fn an_unterminated_mermaid_fence_is_found_and_marked_open() {
    let fs = fences("working:\n```mermaid\ngraph TD\nA-->");
    assert_eq!(fs.len(), 1);
    assert!(!fs[0].closed, "an unclosed fence is still streaming");
    assert_eq!(fs[0].source(), "graph TD\nA-->");
}

#[test]
fn another_language_fence_is_not_mermaid() {
    assert!(fences("```yaml\nkey: mermaid\n```\n").is_empty());
    let blocks = crate::ui::render::finished_blocks("```mermaid\ngraph TD\nA-->B\n```\n");
    assert!(crate::ui::transcript::mermaid::is_mermaid_block(&blocks[0]));
}

// --- cache key and hit -------------------------------------------------------------

#[test]
fn the_cache_key_is_a_hash_of_source_theme_and_width() {
    let a = cache_key("graph TD\nA-->B", "dark", 640);
    assert_eq!(a.len(), 64, "sha256 hex");
    assert!(a.chars().all(|c| c.is_ascii_hexdigit()));
    assert_eq!(a, cache_key("graph TD\nA-->B", "dark", 640));
    assert_ne!(a, cache_key("graph TD\nA-->C", "dark", 640));
    assert_ne!(a, cache_key("graph TD\nA-->B", "light", 640));
    assert_ne!(a, cache_key("graph TD\nA-->B", "dark", 641));
}

#[test]
fn a_cached_picture_is_drawn_without_calling_the_renderer() {
    let mut a = app_with_reply("answer\n```mermaid\ngraph TD\nA-->B\n```\n");
    with_pictures(&mut a);
    configure(&mut a);
    let source = "graph TD\nA-->B";
    let key = cache_key(source, "dark", width_px(a.cfg.width));
    let png = png_bytes(120, 80);
    std::fs::write(cache_path(&a.mermaid.cache_dir, &key), &png).unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = calls.clone();
    a.mermaid.reader = Some(Arc::new(move |_| {
        counter.fetch_add(1, Ordering::SeqCst);
        Err("the cache hit must not reach the renderer".to_string())
    }));
    a.clock(1_000);
    let held = a
        .mermaid
        .held("s.0", 0)
        .expect("the cache hit is a picture");
    assert_eq!(held.px, (120, 80));
    assert_eq!(calls.load(Ordering::SeqCst), 0, "the renderer was called");
    let screen = a.screen(100, 30);
    assert!(
        !placeholder_rows(&screen).is_empty(),
        "{}",
        screen.join("\n")
    );
}

// --- the async swap -----------------------------------------------------------------

#[test]
fn the_fence_is_source_until_the_picture_lands_then_the_card_replaces_it() {
    let mut a = app_with_reply("answer\n```mermaid\ngraph TD\nA-->B\n```\n");
    with_pictures(&mut a);
    configure(&mut a);
    // Before the render is asked for: the fence is drawn as its source, no card and no reason.
    let before = a.screen(100, 30);
    let joined = before.join("\n");
    assert!(joined.contains("A-->B"), "the source is drawn:\n{joined}");
    assert!(
        placeholder_rows(&before).is_empty(),
        "no picture before the render"
    );
    assert!(!joined.contains("click for source"), "{joined}");

    a.mermaid.reader = Some(Arc::new(|_| Ok(png_bytes(120, 80))));
    settle(&mut a);
    assert!(a.mermaid.held("s.0", 0).is_some(), "the picture landed");
    let after = a.screen(100, 30);
    let joined = after.join("\n");
    let rows = placeholder_rows(&after);
    assert!(!rows.is_empty(), "no picture rows:\n{joined}");
    assert!(
        after.iter().any(|l| l.contains("mermaid")
            && l.contains("120×80")
            && l.contains("click for source")),
        "the card's header:\n{joined}"
    );
    assert!(
        !joined.contains("A-->B"),
        "the source is replaced by the picture:\n{joined}"
    );
    // The bytes and their placement went to the terminal once.
    let uploads = a.take_image_uploads();
    assert_eq!(uploads.len(), 2, "an upload and a placement");
    let _ = a.screen(100, 30);
    assert!(a.take_image_uploads().is_empty(), "the bytes went twice");
}

#[test]
fn two_fences_render_as_two_cards() {
    let text = "one\n```mermaid\ngraph TD\nA-->B\n```\ntwo\n```mermaid\ngraph LR\nC-->D\n```\n";
    let mut a = app_with_reply(text);
    with_pictures(&mut a);
    configure(&mut a);
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = calls.clone();
    a.mermaid.reader = Some(Arc::new(move |_req| {
        let n = counter.fetch_add(1, Ordering::SeqCst);
        Ok(png_bytes(100 + n as u32, 60))
    }));
    settle(&mut a);
    assert!(a.mermaid.held("s.0", 0).is_some());
    assert!(a.mermaid.held("s.0", 1).is_some());
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    let screen = a.screen(120, 80);
    let headers = screen
        .iter()
        .filter(|l| l.contains("mermaid") && l.contains("click for source"))
        .count();
    assert_eq!(headers, 2, "{}", screen.join("\n"));
}

#[test]
fn a_picture_lands_in_the_disk_cache_so_the_next_head_needs_no_renderer() {
    let mut a = app_with_reply("```mermaid\ngraph TD\nA-->B\n```\n");
    with_pictures(&mut a);
    configure(&mut a);
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = calls.clone();
    a.mermaid.reader = Some(Arc::new(move |_| {
        counter.fetch_add(1, Ordering::SeqCst);
        Ok(png_bytes(120, 80))
    }));
    settle(&mut a);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let key = cache_key("graph TD\nA-->B", "dark", width_px(a.cfg.width));
    let path = cache_path(&a.mermaid.cache_dir, &key);
    assert!(path.is_file(), "the render was not cached at {path:?}");
}

// --- fallbacks: source as today, with one line saying why --------------------------

#[test]
fn a_terminal_without_graphics_keeps_the_source_and_says_why() {
    let mut a = app_with_reply("```mermaid\ngraph TD\nA-->B\n```\n");
    configure(&mut a);
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = calls.clone();
    a.mermaid.reader = Some(Arc::new(move |_| {
        counter.fetch_add(1, Ordering::SeqCst);
        Ok(png_bytes(120, 80))
    }));
    let screen = a.screen(100, 30);
    let joined = screen.join("\n");
    assert!(joined.contains("A-->B"), "{joined}");
    assert!(
        joined.contains("mermaid · this terminal draws no pictures"),
        "{joined}"
    );
    settle(&mut a);
    assert_eq!(calls.load(Ordering::SeqCst), 0, "a render was asked for");
    assert!(placeholder_rows(&screen).is_empty());
}

#[test]
fn no_render_config_keeps_the_source_and_says_why() {
    let mut a = app_with_reply("```mermaid\ngraph TD\nA-->B\n```\n");
    with_pictures(&mut a);
    let screen = a.screen(100, 30);
    let joined = screen.join("\n");
    assert!(joined.contains("A-->B"), "{joined}");
    assert!(
        joined.contains("mermaid · no renderer configured"),
        "{joined}"
    );
    assert!(placeholder_rows(&screen).is_empty());
}

#[test]
fn a_missing_token_file_keeps_the_source_and_says_why() {
    let mut a = app_with_reply("```mermaid\ngraph TD\nA-->B\n```\n");
    with_pictures(&mut a);
    a.set_render_config(&leticode_config::RenderKeys {
        mermaid_url: Some("http://127.0.0.1:9/render".to_string()),
        mermaid_token_file: None,
    });
    let screen = a.screen(100, 30);
    assert!(
        screen.join("\n").contains("mermaid · no token file"),
        "{}",
        screen.join("\n")
    );
}

#[test]
fn a_render_error_keeps_the_source_and_shows_the_reason() {
    let mut a = app_with_reply("```mermaid\ngraph TD\nA-->B\n```\n");
    with_pictures(&mut a);
    configure(&mut a);
    a.mermaid.reader = Some(Arc::new(|_| {
        Err("renderer: Parse error on line 1".to_string())
    }));
    settle(&mut a);
    let screen = a.screen(100, 30);
    let joined = screen.join("\n");
    assert!(joined.contains("A-->B"), "the source stays:\n{joined}");
    assert!(
        joined.contains("mermaid · renderer: Parse error on line 1"),
        "{joined}"
    );
    assert!(placeholder_rows(&screen).is_empty());
}

#[test]
fn a_timed_out_render_keeps_the_source_and_says_timed_out() {
    let mut a = app_with_reply("```mermaid\ngraph TD\nA-->B\n```\n");
    with_pictures(&mut a);
    configure(&mut a);
    // The worker sleeps past the timeout; the head gives up on its own clock.
    a.mermaid.reader = Some(Arc::new(|_| {
        std::thread::sleep(std::time::Duration::from_millis(150));
        Ok(png_bytes(120, 80))
    }));
    let _ = a.screen(100, 30);
    a.clock(0);
    assert!(a.mermaid_held_or_pending("s.0", 0), "the render started");
    a.clock(crate::app::mermaid::TIMEOUT_MS + 1);
    let screen = a.screen(100, 30);
    let joined = screen.join("\n");
    assert!(joined.contains("A-->B"), "{joined}");
    assert!(
        joined.contains("mermaid · the renderer timed out"),
        "{joined}"
    );
}

#[test]
fn an_unterminated_fence_stays_source_while_it_streams() {
    let mut a = app_with_reply("drawing:\n```mermaid\ngraph TD\nA-->");
    with_pictures(&mut a);
    configure(&mut a);
    let screen = a.screen(100, 30);
    let joined = screen.join("\n");
    assert!(joined.contains("A-->"), "{joined}");
    assert!(
        !joined.contains("mermaid ·"),
        "an open fence is still arriving, not failed:\n{joined}"
    );
}

// --- the popup a click or Enter opens ----------------------------------------------

fn card_header_row(a: &mut App) -> usize {
    let screen = a.screen(100, 30);
    screen
        .iter()
        .position(|l| l.contains("click for source"))
        .expect("the mermaid card's header")
}

#[test]
fn a_click_on_the_mermaid_card_opens_the_raw_source() {
    let mut a = app_with_reply("answer\n```mermaid\ngraph TD\nA-->B\n```\n");
    with_pictures(&mut a);
    configure(&mut a);
    a.mermaid.reader = Some(Arc::new(|_| Ok(png_bytes(120, 80))));
    settle(&mut a);
    let row = card_header_row(&mut a);
    assert_eq!(
        a.key(Key::Click {
            x: 10,
            y: row as u16
        }),
        None
    );
    match a.diff_popup.as_ref().map(|p| &p.body) {
        Some(crate::app::diff_popup::PopupBody::Notice { text, title, .. }) => {
            assert_eq!(text, "graph TD\nA-->B", "the raw mermaid source");
            let (title, _) = title.as_ref().expect("a titled popup");
            assert!(title.starts_with("mermaid"), "{title}");
        }
        other => panic!("the click opened no source popup: {other:?}"),
    }
    a.key(Key::Esc);
    assert!(a.diff_popup.is_none(), "esc left the popup open");
}

#[test]
fn enter_opens_the_newest_mermaid_card() {
    let mut a = app_with_reply("```mermaid\ngraph TD\nA-->B\n```\n");
    with_pictures(&mut a);
    configure(&mut a);
    a.mermaid.reader = Some(Arc::new(|_| Ok(png_bytes(120, 80))));
    settle(&mut a);
    let _ = a.screen(100, 30);
    assert!(!a.mermaid_rows.is_empty(), "the card's rows are clickable");
    assert_eq!(a.key(Key::Enter), None);
    match a.diff_popup.as_ref().map(|p| &p.body) {
        Some(crate::app::diff_popup::PopupBody::Notice { text, .. }) => {
            assert_eq!(text, "graph TD\nA-->B");
        }
        other => panic!("Enter opened no source popup: {other:?}"),
    }
}

#[test]
fn copy_always_yields_the_mermaid_source() {
    let mut a = app_with_reply("answer\n```mermaid\ngraph TD\nA-->B\n```\n");
    a.set_features(rano::term::Features::ALL);
    with_pictures(&mut a);
    configure(&mut a);
    a.mermaid.reader = Some(Arc::new(|_| Ok(png_bytes(120, 80))));
    settle(&mut a);
    let _ = a.screen(100, 30);
    a.copy_command();
    let copied = a.take_clipboard().expect("the message was copied");
    assert!(
        copied.contains("```mermaid\ngraph TD\nA-->B\n```"),
        "{copied:?}"
    );
}

impl App {
    /// Test-only: is this fence's render in flight or already answered either way? The head's own
    /// `mermaid_busy` covers the job and queue; this names the fence the timeout test started.
    fn mermaid_held_or_pending(&self, item_id: &str, index: usize) -> bool {
        self.mermaid.held(item_id, index).is_some()
            || self.mermaid.failed(item_id, index).is_some()
            || self.mermaid_busy()
    }
}
