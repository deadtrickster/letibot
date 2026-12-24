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
    assert!(crate::ui::transcript::mermaid::is_diagram_block(&blocks[0]));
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
    let before = a.screen(100, 40);
    let joined = before.join("\n");
    assert!(joined.contains("A-->B"), "the source is drawn:\n{joined}");
    assert!(
        placeholder_rows(&before).is_empty(),
        "no picture before the render"
    );
    assert!(!joined.contains("click to open"), "{joined}");

    a.mermaid.reader = Some(Arc::new(|_| Ok(png_bytes(120, 80))));
    settle(&mut a);
    assert!(a.mermaid.held("s.0", 0).is_some(), "the picture landed");
    let after = a.screen(100, 40);
    let joined = after.join("\n");
    let rows = placeholder_rows(&after);
    assert!(!rows.is_empty(), "no picture rows:\n{joined}");
    assert!(
        after
            .iter()
            .any(|l| l.contains("mermaid") && l.contains("120×80") && l.contains("click to open")),
        "the card's header:\n{joined}"
    );
    assert!(
        !joined.contains("A-->B"),
        "the source is replaced by the picture:\n{joined}"
    );
    // The bytes and their placement went to the terminal once.
    let uploads = a.take_image_uploads();
    assert_eq!(uploads.len(), 2, "an upload and a placement");
    let _ = a.screen(100, 40);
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
        .filter(|l| l.contains("mermaid") && l.contains("click to open"))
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
    let screen = a.screen(100, 48);
    screen
        .iter()
        .position(|l| l.contains("click to open"))
        .expect("the mermaid card's header")
}

#[test]
fn a_click_on_the_mermaid_card_opens_the_picture_viewer() {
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
        Some(crate::app::diff_popup::PopupBody::Picture {
            id,
            px,
            whole,
            source,
            ..
        }) => {
            assert_eq!(Some(*id), a.mermaid.held("s.0", 0).map(|h| h.id));
            assert_eq!(*px, (Some(120), Some(80)), "the picture's own pixels");
            assert!(
                *whole,
                "the card opens the picture whole, not shrunk to the pane"
            );
            assert_eq!(source.as_deref(), Some("graph TD\nA-->B"));
        }
        other => panic!("the click opened no picture viewer: {other:?}"),
    }
    // `s` in the viewer is the raw source the card's click showed before.
    a.key(Key::Char('s'));
    match a.diff_popup.as_ref().map(|p| &p.body) {
        Some(crate::app::diff_popup::PopupBody::Notice { text, title, .. }) => {
            assert_eq!(text, "graph TD\nA-->B", "the raw mermaid source");
            let (title, _) = title.as_ref().expect("a titled popup");
            assert!(title.starts_with("mermaid"), "{title}");
        }
        other => panic!("`s` opened no source popup: {other:?}"),
    }
    a.key(Key::Esc);
    assert!(a.diff_popup.is_none(), "esc left the popup open");
}

#[test]
fn enter_focuses_then_opens_the_newest_mermaid_card() {
    let mut a = app_with_reply("```mermaid\ngraph TD\nA-->B\n```\n");
    with_pictures(&mut a);
    configure(&mut a);
    a.mermaid.reader = Some(Arc::new(|_| Ok(png_bytes(120, 80))));
    settle(&mut a);
    let _ = a.screen(100, 48);
    assert!(!a.mermaid_rows.is_empty(), "the card's rows are clickable");
    // The first Enter puts the keyboard on the card (`s` selects in it); the second opens it.
    assert_eq!(a.key(Key::Enter), None);
    assert!(a.mermaid.focus.is_some());
    assert_eq!(a.key(Key::Enter), None);
    match a.diff_popup.as_ref().map(|p| &p.body) {
        Some(crate::app::diff_popup::PopupBody::Picture { px, .. }) => {
            assert_eq!(*px, (Some(120), Some(80)));
        }
        other => panic!("Enter opened no picture viewer: {other:?}"),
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

// --- the same picture under tmux: byte-for-byte as a path that works there ----------

/// tmux's input buffer: a passthrough DCS past this is dropped whole, with nothing said. A
/// picture whose base64 runs past it never reaches the terminal at all - the placeholder rows are
/// ordinary text and are drawn anyway, so the card is a blank rectangle.
const TMUX_DCS_MAX: usize = 1024 * 1024;

/// The DCS units in `bytes`, as tmux's parser sees them: each `\x1bPtmux;` to the ST that closes
/// it, with a doubled ESC inside an escaped ESC and not the end of the sequence.
fn dcs_units(bytes: &[u8]) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        assert!(
            bytes[i..].starts_with(b"\x1bPtmux;"),
            "not the wrapped form at {i}: {:?}",
            String::from_utf8_lossy(&bytes[i..(i + 40).min(bytes.len())])
        );
        i += b"\x1bPtmux;".len();
        let start = i;
        loop {
            assert!(i < bytes.len(), "an unterminated DCS wrapper");
            if bytes[i] == 0x1b {
                if bytes.get(i + 1) == Some(&0x1b) {
                    i += 2;
                    continue;
                }
                assert_eq!(bytes.get(i + 1), Some(&b'\\'), "ST is what closes a DCS");
                out.push(bytes[start..i].to_vec());
                i += 2;
                break;
            }
            i += 1;
        }
    }
    out
}

/// The integer value of `key=` in a kitty command's control data.
fn kitty_param(cmd: &str, key: &str) -> Option<u32> {
    cmd.split(&[';', ','][..])
        .find_map(|f| f.strip_prefix(key).and_then(|v| v.parse().ok()))
}

/// The `a=p` placement command's control part, from one upload.
fn placement_of(uploads: &[Vec<u8>]) -> String {
    uploads
        .iter()
        .map(|u| unwrap_dcs(u))
        .find(|u| u.contains("a=p,"))
        .expect("a placement went out")
}

/// The id the placeholder rows name in their foreground colour: 24 bits, as the protocol reads
/// them. A row without one is not a picture's row.
fn placeholder_id(row: &str) -> Option<u32> {
    let at = row.find("\x1b[38;2;")?;
    let rest = &row[at + "\x1b[38;2;".len()..];
    let nums: Vec<u32> = rest
        .split('m')
        .next()?
        .split(';')
        .filter_map(|n| n.parse().ok())
        .collect();
    (nums.len() == 3).then(|| (nums[0] << 16) | (nums[1] << 8) | nums[2])
}

/// The kitty stream inside the wrappers, as the terminal sees it: each ESC un-doubled and each
/// DCS header taken off.
fn unwrap_dcs(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes)
        .replace("\x1b\x1b", "\x1b")
        .replace("\x1bPtmux;", "")
}

/// One kitty upload's base64 chunks, as `(control, data)` pairs: the first carries the header,
/// the rest continue it, and every one but the last says `m=1`.
fn upload_chunks(bytes: &[u8]) -> Vec<(String, String)> {
    unwrap_dcs(bytes)
        .split("\x1b\\")
        .filter_map(|seq| {
            let body = seq.strip_prefix("\x1b_G")?;
            let (ctl, data) = body.split_once(';')?;
            Some((ctl.to_string(), data.to_string()))
        })
        .collect()
}

/// Every DCS the head wraps for tmux carries ONE kitty sequence. tmux forwards each DCS as a
/// unit and drops one past its input buffer, so a whole multi-megabyte upload in one wrapper is
/// a card drawn as placeholder rows over an image the terminal never received.
#[test]
fn behind_tmux_each_uploaded_chunk_is_its_own_dcs() {
    let mut a = app_with_reply("answer\n```mermaid\ngraph TD\nA-->B\n```\n");
    a.set_proto(rano::term::Proto::KittyPassthrough);
    let _ = a.screen(200, 40);
    configure(&mut a);
    // 120x80 of the uncompressed fixture is tens of KB of PNG: several 4096-byte chunks.
    a.mermaid.reader = Some(Arc::new(|_| Ok(png_bytes(120, 80))));
    settle(&mut a);
    let _ = a.screen(200, 40);
    let uploads = a.take_image_uploads();
    assert_eq!(uploads.len(), 2, "an upload and a placement");
    let b64 = letibot_transcript::media::encode_base64(&png_bytes(120, 80));
    let chunks = b64.len().div_ceil(4096);
    assert!(chunks > 1, "the fixture must need several chunks: {chunks}");
    for stream in &uploads {
        for unit in dcs_units(stream) {
            assert!(
                unit.len() < TMUX_DCS_MAX,
                "a DCS of {} bytes is past tmux's input buffer and is dropped whole",
                unit.len()
            );
            let apcs = unwrap_dcs(&unit).matches("\x1b_G").count();
            assert_eq!(
                apcs,
                1,
                "one kitty sequence per DCS, {} in one of {} bytes",
                apcs,
                unit.len()
            );
        }
    }
    // And the upload itself is still the whole picture: every chunk present, `m=1` but the last.
    let parts = upload_chunks(&uploads[0]);
    assert_eq!(parts.len(), chunks, "every chunk went out");
    for (k, (ctl, _)) in parts.iter().enumerate() {
        let more = kitty_param(ctl, "m=");
        assert_eq!(
            more,
            Some(u32::from(k + 1 < chunks)),
            "chunk {k} of {chunks}: {ctl:?}"
        );
        if k == 0 {
            assert!(ctl.starts_with("a=t,f=100,i="), "the header: {ctl:?}");
        }
    }
}

/// The picture a mermaid card draws under tmux is the same picture a direct kitty terminal gets:
/// the placeholder rows and the placement agree on the id, the box and the grid, and nothing the
/// terminal needs is missing. The id rides a 24-bit colour, so a hash wider than that is an image
/// the terminal can never match.
#[test]
fn the_mermaid_card_puts_its_placeholders_and_its_placement_in_one_box() {
    let mut a = app_with_reply("answer\n```mermaid\ngraph LR\nA-->B\n```\n");
    a.set_proto(rano::term::Proto::KittyPassthrough);
    let _ = a.screen(200, 60);
    configure(&mut a);
    a.mermaid.reader = Some(Arc::new(|_| Ok(png_bytes(960, 2658))));
    settle(&mut a);
    let screen = a.screen(200, 60);
    let uploads = a.take_image_uploads();
    let place = placement_of(&uploads);
    assert!(place.contains("U=1"), "a virtual placement: {place:?}");
    let (id, cols, rows) = (
        kitty_param(&place, "i=").expect("the id"),
        kitty_param(&place, "c=").expect("the columns"),
        kitty_param(&place, "r=").expect("the rows"),
    );
    assert!(id > 0 && id <= 0x00ff_ffff, "a 24-bit id, got {id:#x}");
    assert_eq!(kitty_param(&place, "p="), Some(1), "the placement id");
    assert_eq!(
        cols,
        crate::ui::transcript::mermaid::card_width(a.cfg.width),
        "the card fills the transcript's width less its inset"
    );
    assert_eq!(rows, crate::ui::transcript::mermaid::CARD_ROWS);
    // The upload goes out under the same id, in 4096-byte chunks.
    let first = upload_chunks(&uploads[0])
        .into_iter()
        .next()
        .expect("a transmission");
    assert_eq!(kitty_param(&first.0, "i="), Some(id), "{:?}", first.0);
    // The rows are the grid the placement names: the rows the frame drew, each carrying its own
    // row diacritic, the first cell of each also naming column 0, and the id in the foreground.
    let drawn: Vec<&String> = screen.iter().filter(|l| l.contains(PLACEHOLDER)).collect();
    assert_eq!(
        drawn.len() as u32,
        rows,
        "one placeholder row per row asked for"
    );
    let diacritics = [
        '\u{0305}', '\u{030D}', '\u{030E}', '\u{0310}', '\u{0312}', '\u{033D}', '\u{033E}',
        '\u{033F}', '\u{0346}', '\u{034A}', '\u{034B}', '\u{034C}', '\u{0350}', '\u{0351}',
        '\u{0352}', '\u{0357}', '\u{035B}', '\u{0363}', '\u{0364}', '\u{0365}', '\u{0366}',
        '\u{0367}', '\u{0368}', '\u{0369}', '\u{036A}', '\u{036B}', '\u{036C}', '\u{036D}',
        '\u{036E}', '\u{036F}',
    ];
    for (r, row) in drawn.iter().enumerate() {
        assert_eq!(placeholder_id(row), Some(id), "row {r} names the id");
        let cells: Vec<char> = row.chars().skip_while(|c| *c != PLACEHOLDER).collect();
        assert_eq!(
            cells[0], PLACEHOLDER,
            "a row is placeholders from its first cell"
        );
        assert_eq!(cells[1], diacritics[r], "row {r} names its row");
        assert_eq!(cells[2], diacritics[0], "row {r} starts at column 0");
        assert_eq!(
            row.matches(PLACEHOLDER).count() as u32,
            cols,
            "row {r} is as wide as the placement"
        );
    }
    // The id also rides the placement id in the underline colour, which is how a terminal with
    // two placements picks the right one.
    assert!(drawn[0].contains("\x1b[58;2;0;0;1m"), "the placement id");
}

/// A 2658-pixel-tall diagram is drawn at the card's full width - the transcript's less the card's
/// inset - and cut to [`CARD_ROWS`] rows rather than shrunk to a sliver: the placement names the
/// top of the picture in its own pixels, and the footer says the rest is a click away.
#[test]
fn a_tall_mermaid_card_fills_the_transcript_width_and_crops_the_rest() {
    let mut a = app_with_reply("answer\n```mermaid\ngraph LR\nA-->B\n```\n");
    a.set_proto(rano::term::Proto::Kitty);
    let _ = a.screen(200, 60);
    configure(&mut a);
    a.mermaid.reader = Some(Arc::new(|_| Ok(png_bytes(960, 2658))));
    settle(&mut a);
    let screen = a.screen(200, 60);
    let card_cols = crate::ui::transcript::mermaid::card_width(a.cfg.width);
    let drawn = placeholder_rows(&screen);
    assert_eq!(
        drawn.len() as u32,
        crate::ui::transcript::mermaid::CARD_ROWS,
        "a card of {} rows is a page, not a card: {}",
        drawn.len(),
        screen.join("\n")
    );
    for y in &drawn {
        assert_eq!(
            screen[*y].matches(PLACEHOLDER).count() as u32,
            card_cols,
            "a placeholder row is narrower than the card: {}",
            screen[*y]
        );
    }
    let joined = screen.join("\n");
    assert!(joined.contains("960×2658"), "the size the renderer gave");
    assert!(joined.contains("click to open"), "the header's door");
    assert!(
        joined.contains(crate::ui::transcript::mermaid::MORE),
        "the footer naming the rest: {joined}"
    );
    // The placement is the grid the rows draw, and the source rectangle it fills is the top of the
    // picture at the card's own width: one shape, nothing shrunk and nothing stretched.
    let place = placement_of(&a.take_image_uploads());
    assert_eq!(kitty_param(&place, "c="), Some(card_cols), "{place:?}");
    assert_eq!(
        kitty_param(&place, "r="),
        Some(crate::ui::transcript::mermaid::CARD_ROWS),
        "{place:?}"
    );
    assert_eq!(kitty_param(&place, "x="), Some(0), "{place:?}");
    assert_eq!(kitty_param(&place, "y="), Some(0), "{place:?}");
    assert_eq!(kitty_param(&place, "w="), Some(960), "{place:?}");
    let src_h = kitty_param(&place, "h=").expect("the crop's height") as i64;
    let (cw, ch) = rano::term::graphics::cell_px();
    let want = (960.0 * (crate::ui::transcript::mermaid::CARD_ROWS * ch) as f64
        / (card_cols * cw) as f64)
        .round() as i64;
    assert!(
        (src_h - want).abs() <= 2,
        "a crop {src_h} px tall on a {card_cols}-column card is not the picture's shape ({want})"
    );
}

/// A diagram that fits the cap is drawn whole at the card's width and carries no footer: the card
/// only crops what it cannot hold.
#[test]
fn a_short_mermaid_card_is_whole_and_carries_no_footer() {
    let mut a = app_with_reply("answer\n```mermaid\ngraph LR\nA-->B\n```\n");
    a.set_proto(rano::term::Proto::Kitty);
    let _ = a.screen(200, 60);
    configure(&mut a);
    a.mermaid.reader = Some(Arc::new(|_| Ok(png_bytes(960, 200))));
    settle(&mut a);
    let screen = a.screen(200, 60);
    let card_cols = crate::ui::transcript::mermaid::card_width(a.cfg.width);
    let drawn = placeholder_rows(&screen);
    let want_rows = (card_cols * 200).div_ceil(960 * 2);
    assert_eq!(drawn.len() as u32, want_rows, "{}", screen.join("\n"));
    assert!(
        !screen
            .join("\n")
            .contains(crate::ui::transcript::mermaid::MORE),
        "a card that holds the picture says nothing is cut: {}",
        screen.join("\n")
    );
    let place = placement_of(&a.take_image_uploads());
    assert_eq!(kitty_param(&place, "c="), Some(card_cols), "{place:?}");
    assert_eq!(kitty_param(&place, "r="), Some(want_rows), "{place:?}");
    assert!(
        !place.contains("w=") && !place.contains("h="),
        "a whole picture is not cropped: {place:?}"
    );
}

/// A resize places every picture again at the box the frame gives it. A card's box is the
/// transcript's width and the capped height it draws (`card`), so a width change cannot leave the
/// terminal's image at another shape with the card's rows over it.
#[test]
fn a_resize_places_a_mermaid_card_in_the_box_it_draws() {
    let mut a = app_with_reply("answer\n```mermaid\ngraph LR\nA-->B\n```\n");
    a.set_proto(rano::term::Proto::Kitty);
    let _ = a.screen(200, 60);
    configure(&mut a);
    a.mermaid.reader = Some(Arc::new(|_| Ok(png_bytes(960, 2658))));
    settle(&mut a);
    let _ = a.screen(200, 60);
    let _ = a.take_image_uploads();
    // A narrower frame: another card width, so the upload pass places the card again.
    let screen = a.screen(120, 60);
    let rows = placeholder_rows(&screen);
    assert!(!rows.is_empty(), "{}", screen.join("\n"));
    let card_cols = crate::ui::transcript::mermaid::card_width(a.cfg.width);
    for y in &rows {
        assert_eq!(
            screen[*y].matches(PLACEHOLDER).count() as u32,
            card_cols,
            "the row at {y} was not drawn at the card's new width"
        );
    }
    let place = placement_of(&a.take_image_uploads());
    assert_eq!(
        kitty_param(&place, "r="),
        Some(rows.len() as u32),
        "the row re-placed at another shape than it draws: {place:?}"
    );
    assert_eq!(
        kitty_param(&place, "c="),
        Some(card_cols),
        "the card was not re-placed at the frame's width: {place:?}"
    );
    assert_eq!(rows.len() as u32, crate::ui::transcript::mermaid::CARD_ROWS);
}

/// What a frame's uploads tell the terminal, one string per upload, DCS wrappers taken off.
fn told_uploads(a: &mut App) -> Vec<String> {
    a.take_image_uploads()
        .iter()
        .map(|u| unwrap_dcs(u))
        .collect()
}

/// The last `a=p,` placement among a frame's uploads, its control data as the terminal reads it.
fn last_placement(told: &[String]) -> Option<String> {
    told.iter()
        .flat_map(|u| u.split('\x1b'))
        .filter(|c| c.starts_with("_Ga=p,"))
        .map(|c| c.split(';').next().unwrap_or(c).to_string())
        .next_back()
}

/// A tall diagram opens in the picture viewer whole: the pane's full width and the rows its shape
/// takes, taller than the pane - which the popup scrolls, cropping the placement to the slice on
/// the screen instead of shrinking the picture into the box.
#[test]
fn a_tall_mermaid_card_opens_whole_in_a_viewer_that_scrolls() {
    let mut a = app_with_reply("answer\n```mermaid\ngraph LR\nA-->B\n```\n");
    with_pictures(&mut a);
    configure(&mut a);
    a.mermaid.reader = Some(Arc::new(|_| Ok(png_bytes(960, 2658))));
    settle(&mut a);
    let row = card_header_row(&mut a);
    let _ = a.take_image_uploads();
    let _ = a.key(Key::Click {
        x: 10,
        y: row as u16,
    });
    let screen = a.screen(100, 40);
    let first = last_placement(&told_uploads(&mut a)).expect("the viewer placed the picture");
    assert!(
        !first.contains("U=1"),
        "a box past the row table is placed at the cursor: {first:?}"
    );
    assert!(
        a.take_picture_caret(),
        "the caret belongs back where the frame parked it"
    );
    let pane_cols = a.cfg.width - 4;
    let natural = (pane_cols as u64 * 2658).div_ceil(960 * 2) as u32;
    assert!(
        natural > rano::term::graphics::IMAGE_MAX_ROWS,
        "the fixture must be past the placeholder table: {natural} rows"
    );
    assert_eq!(
        kitty_param(&first, "c="),
        Some(pane_cols as u32),
        "the whole view is the pane's full width, not the picture's fit: {first:?}"
    );
    let visible = kitty_param(&first, "r=").expect("r=");
    assert!(
        visible < natural,
        "the box is the pane's rows ({visible}) of the diagram's {natural}"
    );
    assert_eq!(kitty_param(&first, "x="), Some(0), "{first:?}");
    assert_eq!(kitty_param(&first, "y="), Some(0), "{first:?}");
    assert_eq!(kitty_param(&first, "w="), Some(960), "{first:?}");
    let want_h = (2658.0 * visible as f64 / natural as f64).ceil() as u32;
    assert_eq!(
        kitty_param(&first, "h="),
        Some(want_h),
        "the top {visible} rows of the picture, in its own pixels: {first:?}"
    );
    // The edge names the keys that read a diagram taller than the pane, and the source door.
    let edge = screen
        .iter()
        .find(|l| l.contains('╰'))
        .cloned()
        .expect("the popup's bottom edge");
    assert!(edge.contains("pgup/pgdn"), "{edge}");
    assert!(edge.contains("s source"), "{edge}");
    // Scrolling one row writes the placement again, cropped one row further down.
    a.key(Key::Down);
    let _ = a.screen(100, 40);
    let second = last_placement(&told_uploads(&mut a)).expect("the scrolled placement");
    assert_eq!(
        kitty_param(&second, "y="),
        Some(2658 / natural),
        "the crop follows the scroll: {second:?}"
    );
    assert_eq!(kitty_param(&second, "r="), Some(visible), "{second:?}");
    assert_eq!(
        kitty_param(&second, "c="),
        Some(pane_cols as u32),
        "{second:?}"
    );
}

// --- a tall diagram drawn left to right --------------------------------------------------------

/// A `flowchart TD` that came back taller than twice its width is asked for left to right: the
/// LR drawing is the one the card can show whole and at its width, and the tall first render is
/// freed once it is replaced.
#[test]
fn a_tall_flowchart_is_rendered_left_to_right() {
    let mut a = app_with_reply("answer\n```mermaid\nflowchart TD\nA-->B\n```\n");
    with_pictures(&mut a);
    configure(&mut a);
    let seen = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let log = seen.clone();
    a.mermaid.reader = Some(Arc::new(move |req| {
        log.lock().unwrap().push(req.source.clone());
        if req.source.contains(" LR") {
            Ok(png_bytes(1600, 400))
        } else {
            Ok(png_bytes(960, 2658))
        }
    }));
    settle(&mut a);
    let calls = seen.lock().unwrap().clone();
    assert_eq!(
        calls,
        vec![
            "flowchart TD\nA-->B".to_string(),
            "flowchart LR\nA-->B".to_string()
        ],
        "the tall drawing is asked for left to right"
    );
    let held = a.mermaid.held("s.0", 0).expect("a picture");
    assert_eq!(
        held.px,
        (1600, 400),
        "the LR drawing replaced the tall one, so the card shows the whole diagram"
    );
    let want_id = rano::term::graphics::image_id(&format!(
        "mermaid:{}",
        cache_key("flowchart LR\nA-->B", "dark", width_px(a.cfg.width))
    ));
    assert_eq!(held.id, want_id, "the LR drawing under its own id");
    // The card is the wide drawing at the transcript's width, with nothing cut off.
    let screen = a.screen(100, 30);
    let joined = screen.join("\n");
    assert!(joined.contains("1600×400"), "{joined}");
    assert!(
        !joined.contains(crate::ui::transcript::mermaid::MORE),
        "the whole diagram fits the card: {joined}"
    );
    // The upload went out once under the LR id, and the tall picture's bytes were freed.
    let uploads = a.take_image_uploads();
    let tall_id = rano::term::graphics::image_id(&format!(
        "mermaid:{}",
        cache_key("flowchart TD\nA-->B", "dark", width_px(a.cfg.width))
    ));
    assert!(
        uploads.iter().any(|u| {
            let s = unwrap_dcs(u);
            s.contains(&format!("a=t,f=100,i={want_id},"))
        }),
        "the LR picture was not uploaded"
    );
    assert!(
        uploads.iter().any(|u| {
            let s = unwrap_dcs(u);
            s.contains(&format!("a=d,d=I,i={tall_id},"))
        }),
        "the replaced tall picture was left in the terminal's memory"
    );
}

/// A wide drawing is not turned: LR is for a diagram whose aspect is under a half.
#[test]
fn a_wide_flowchart_is_not_asked_to_turn() {
    let mut a = app_with_reply("```mermaid\nflowchart TD\nA-->B\n```\n");
    with_pictures(&mut a);
    configure(&mut a);
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = calls.clone();
    let seen = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let log = seen.clone();
    a.mermaid.reader = Some(Arc::new(move |req| {
        counter.fetch_add(1, Ordering::SeqCst);
        log.lock().unwrap().push(req.source.clone());
        Ok(png_bytes(1600, 400))
    }));
    settle(&mut a);
    assert_eq!(calls.load(Ordering::SeqCst), 1, "{seen:?}");
    assert_eq!(a.mermaid.held("s.0", 0).map(|h| h.px), Some((1600, 400)));
}

/// A tall drawing whose type is not a flowchart is not rewritten: there is no left-to-right form of
/// a sequence diagram, and a wrong diagram is worse than a tall one.
#[test]
fn a_tall_diagram_that_is_not_a_flowchart_is_not_rewritten() {
    let mut a = app_with_reply("```mermaid\nsequenceDiagram\nA->>B: hi\n```\n");
    with_pictures(&mut a);
    configure(&mut a);
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = calls.clone();
    let seen = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let log = seen.clone();
    a.mermaid.reader = Some(Arc::new(move |req| {
        counter.fetch_add(1, Ordering::SeqCst);
        log.lock().unwrap().push(req.source.clone());
        Ok(png_bytes(960, 2658))
    }));
    settle(&mut a);
    assert_eq!(calls.load(Ordering::SeqCst), 1, "{seen:?}");
    assert_eq!(a.mermaid.held("s.0", 0).map(|h| h.px), Some((960, 2658)));
}

/// A redraw that failed leaves the picture the card already had: the diagram is drawn the way the
/// first render drew it, and no reason line stands where a picture is.
#[test]
fn a_failed_lr_redraw_keeps_the_tall_picture() {
    let mut a = app_with_reply("```mermaid\nflowchart TD\nA-->B\n```\n");
    with_pictures(&mut a);
    configure(&mut a);
    a.mermaid.reader = Some(Arc::new(|req| {
        if req.source.contains(" LR") {
            Err("renderer: the redraw failed".to_string())
        } else {
            Ok(png_bytes(960, 2658))
        }
    }));
    settle(&mut a);
    assert_eq!(
        a.mermaid.held("s.0", 0).map(|h| h.px),
        Some((960, 2658)),
        "the tall picture stands"
    );
    let joined = a.screen(100, 48).join("\n");
    assert!(joined.contains("960×2658"), "{joined}");
    assert!(
        !joined.contains("the redraw failed"),
        "a failed redraw is not a reason on the card: {joined}"
    );
}

/// The rewrite itself: only a top-down flowchart header, in place, everything else the same.
#[test]
fn swap_tall_source_rewrites_only_a_top_down_flowchart_header() {
    use crate::app::mermaid::swap_tall_source;
    assert_eq!(
        swap_tall_source("flowchart TD\nA-->B").as_deref(),
        Some("flowchart LR\nA-->B")
    );
    assert_eq!(
        swap_tall_source("graph TB\nA-->B\n").as_deref(),
        Some("graph LR\nA-->B\n")
    );
    assert_eq!(
        swap_tall_source("flowchart TD;\nA-->B").as_deref(),
        Some("flowchart LR;\nA-->B")
    );
    assert_eq!(
        swap_tall_source("%%{init: {'theme':'dark'}}%%\nflowchart TD\nA-->B").as_deref(),
        Some("%%{init: {'theme':'dark'}}%%\nflowchart LR\nA-->B")
    );
    assert_eq!(
        swap_tall_source("---\nconfig: x\n---\nflowchart TB\nA-->B").as_deref(),
        Some("---\nconfig: x\n---\nflowchart LR\nA-->B")
    );
    assert_eq!(
        swap_tall_source("  flowchart TD %% a comment\nA").as_deref(),
        Some("  flowchart LR %% a comment\nA")
    );
    assert_eq!(swap_tall_source("flowchart LR\nA-->B"), None);
    assert_eq!(swap_tall_source("graph RL\nA-->B"), None);
    assert_eq!(swap_tall_source("sequenceDiagram\nA->>B: hi"), None);
    assert_eq!(swap_tall_source("classDiagram\nclass A"), None);
    assert_eq!(swap_tall_source("flowchart TDX\nA-->B"), None);
    assert_eq!(swap_tall_source("flowchart TD an extra word\nA"), None);
    assert_eq!(swap_tall_source("A-->B\nflowchart TD"), None);
    assert_eq!(
        swap_tall_source("---\nno closing fence\nflowchart TD"),
        None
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
