//! One presentation in tmux and out: the drawn rows are identical and only the bytes' wrapping
//! differs. Every picture the head draws - an operator's attachment, a tool result's image, a
//! room chat picture, a PDF page, a mermaid card and the viewer - uses kitty virtual placements
//! and U+10EEEE placeholder cells both through tmux's passthrough and directly.

use super::*;
use crate::app::diff_popup::PopupBody;
use serde_json::json;
use std::sync::Arc;

/// The placeholder a kitty terminal replaces with a slice of the picture.
const PLACEHOLDER: char = '\u{10EEEE}';

/// The terminal as rano decides it, through tmux and directly: the same features, and only the
/// picture protocol's transport differs (`KittyPassthrough` against `Kitty`).
fn terminal(a: &mut App, in_tmux: bool) {
    let f = rano::term::Features::from_env("xterm-ghostty", "ghostty", in_tmux, "all");
    let want = if in_tmux {
        rano::term::Proto::KittyPassthrough
    } else {
        rano::term::Proto::Kitty
    };
    assert_eq!(f.proto, want, "the fixture's premise");
    a.set_features(f);
}

fn transcript_base(a: &mut App) {
    a.apply(hello(
        "s",
        vec![brief("s", "one", false)],
        Hub::new("s").snapshot(),
    ));
}

fn data_ref(png: &[u8]) -> String {
    format!(
        "data:image/png;base64,{}",
        letibot_transcript::media::encode_base64(png)
    )
}

fn unique_dir(tag: &str) -> std::path::PathBuf {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let d = std::env::temp_dir().join(format!(
        "lb-same-{tag}-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// The bytes of a tmux passthrough as the terminal sees them: every DCS header taken off and each
/// doubled ESC un-doubled. What is left must be the direct terminal's bytes, byte for byte.
fn unwrap_tmux(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        assert!(
            bytes[i..].starts_with(b"\x1bPtmux;"),
            "not a DCS wrapper at {i}: {:?}",
            String::from_utf8_lossy(&bytes[i..(i + 40).min(bytes.len())])
        );
        i += b"\x1bPtmux;".len();
        loop {
            assert!(i < bytes.len(), "an unterminated DCS wrapper");
            if bytes[i] == 0x1b {
                if bytes.get(i + 1) == Some(&0x1b) {
                    out.push(0x1b);
                    i += 2;
                    continue;
                }
                assert_eq!(bytes.get(i + 1), Some(&b'\\'), "ST is what closes a DCS");
                i += 2;
                break;
            }
            out.push(bytes[i]);
            i += 1;
        }
    }
    out
}

/// An image a tool read: drawn inline under its card.
fn tool_result_image(a: &mut App) -> (usize, usize) {
    transcript_base(a);
    let media = letibot_transcript::media::Media::of("shot.png", &png_header(320, 200))
        .expect("a complete PNG is a picture");
    shell_row(
        a,
        1,
        "r661.tool",
        "tool_result",
        TranscriptItem::ToolResult {
            call_id: "c0".into(),
            name: "read".into(),
            outcome: letibot_transcript::ToolOutcome::Ok,
            payload: "image/png 320×200".into(),
            edits: Vec::new(),
            origin: None,
            media: Some(media),
            ran_ms: None,
            decision: None,
            blobs: Vec::new(),
        },
    );
    (100, 30)
}

/// The operator's own attachment: the picture under the prompt's chip.
fn attachment(a: &mut App) -> (usize, usize) {
    transcript_base(a);
    shell_row(
        a,
        1,
        "r661.attach",
        "user",
        TranscriptItem::User {
            speaker: letibot_transcript::Speaker::Operator,
            parts: vec![
                UserPart::Text {
                    text: "what is this? [image 1 · png · 1 KiB]".into(),
                },
                UserPart::Image {
                    media_type: "image/png".into(),
                    data_ref: data_ref(&png_header(320, 200)),
                },
            ],
        },
    );
    (100, 30)
}

/// A picture message in the host room, its blob answered and held.
fn chat_image(a: &mut App) -> (usize, usize) {
    use super::rooms::{history, reply, reply_as, rooms_reply};
    a.clock(1_000);
    let first = a.command("rooms");
    assert!(matches!(first, Some(Action::RoomChat { .. })), "{first:?}");
    a.take_actions();
    reply(a, rooms_reply(&[("host", 2, 1, 0)]));
    let message = json!({
        "seq": 1,
        "ts": 1_793_735_794_000u64,
        "room": "host",
        "author": "s-a",
        "kind": "chat",
        "attachments": [{"id": "r661blob", "mime": "image/png", "name": "shot.png",
                         "bytes": 128, "w": 640, "h": 320}],
        "text": "look ![shot](blob:r661blob)",
    });
    reply(a, history("host", vec![message]));
    // A frame sets the width the cache's box is cut at.
    let _ = a.screen(100, 30);
    let png = png_header(640, 320);
    reply_as(
        a,
        "blob:r661blob",
        json!({
            "type": "blob_part",
            "attachment": {"id": "r661blob", "mime": "image/png", "name": "shot.png",
                           "bytes": png.len(), "w": 640, "h": 320},
            "offset": 0,
            "data": letibot_transcript::media::encode_base64(&png),
            "last": true,
        }),
    );
    (100, 30)
}

fn settle_pdf(a: &mut App) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    let _ = a.screen(100, 30);
    a.clock(1);
    while a.pdf_busy() && std::time::Instant::now() < deadline {
        a.clock(1);
        std::thread::yield_now();
    }
    a.clock(1);
}

/// A document in a prompt: the card's first page, once the fixture rasterizer answers.
fn pdf_page(a: &mut App) -> (usize, usize) {
    transcript_base(a);
    let bytes = letibot_transcript::testing::pdf("the answer is 42");
    let media = letibot_transcript::media::Media::document("memo.pdf", &bytes).expect("a pdf");
    shell_row(
        a,
        1,
        "r661.pdf",
        "user",
        TranscriptItem::User {
            speaker: letibot_transcript::Speaker::Operator,
            parts: vec![
                UserPart::Text {
                    text: "summarise this [file 1 · memo.pdf · 900 B]".into(),
                },
                UserPart::Document {
                    media_type: media.mime.clone(),
                    data_ref: media.data_ref.clone(),
                    filename: "memo.pdf".into(),
                },
            ],
        },
    );
    a.pdf_reader = Arc::new(|req: &crate::app::pdf::PageRequest| {
        let mut answer = crate::app::pdf::Answer {
            pages: Some(2),
            ..Default::default()
        };
        if req.picture {
            answer.png = Some(png_header(612, 240));
        } else {
            answer.text = Some(format!("page {} of the memo", req.page + 1));
        }
        answer
    });
    let _ = a.screen(100, 30);
    settle_pdf(a);
    (100, 30)
}

fn settle_mermaid(a: &mut App) {
    for _ in 0..400 {
        a.clock(1_000);
        if !a.mermaid_busy() {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    panic!("the mermaid render never settled");
}

/// A mermaid fence swapped for its picture card by the fixture renderer.
fn mermaid_card(a: &mut App) -> (usize, usize) {
    transcript_base(a);
    shell_row(
        a,
        1,
        "r661.mermaid",
        "assistant",
        TranscriptItem::Assistant {
            text: "answer\n```mermaid\ngraph TD\nA-->B\n```\n".into(),
            tool_calls: Vec::new(),
            truncated: false,
        },
    );
    a.mermaid.cache_dir = unique_dir("mermaid");
    let _ = a.screen(100, 30);
    a.set_render_config(&leticode_config::RenderKeys {
        mermaid_url: Some("http://127.0.0.1:9/render".to_string()),
        mermaid_token_file: Some("/tmp/letibot-mermaid-test.token".to_string()),
    });
    a.mermaid.reader = Some(Arc::new(|_| Ok(png_header(120, 80))));
    settle_mermaid(a);
    (100, 30)
}

/// The picture viewer open over the conversation: the enlarged picture on placeholders.
fn picture_viewer(a: &mut App) -> (usize, usize) {
    let png = png_header(320, 200);
    a.open_popup(PopupBody::Picture {
        id: 0x0a_b0_c0,
        png: letibot_transcript::media::encode_base64(&png),
        media_type: "image/png".into(),
        px: (Some(320), Some(200)),
        bytes: png.len(),
        source: None,
        whole: false,
    });
    (100, 30)
}

/// One picture fixture: content into `App`, then the frame size to draw it at.
type Case = fn(&mut App) -> (usize, usize);

/// The same transcript draws the same rows through tmux and directly - a picture of every kind
/// the head knows - and the bytes that leave differ only in their DCS wrapping.
#[test]
fn every_picture_is_the_same_presentation_in_tmux_and_out() {
    let cases: &[(&str, Case)] = &[
        ("image tool result", tool_result_image),
        ("attachment", attachment),
        ("chat image", chat_image),
        ("pdf page", pdf_page),
        ("mermaid card", mermaid_card),
        ("picture viewer", picture_viewer),
    ];
    for (name, setup) in cases {
        let mut off = app();
        let mut on = app();
        terminal(&mut off, false);
        terminal(&mut on, true);
        let size = setup(&mut off);
        let _ = setup(&mut on);
        let rows_off = off.screen(size.0, size.1);
        let rows_on = on.screen(size.0, size.1);
        assert!(
            rows_off.iter().any(|l| l.contains(PLACEHOLDER)),
            "{name}: the fixture drew no picture:\n{}",
            rows_off.join("\n")
        );
        assert_eq!(
            rows_on,
            rows_off,
            "{name}: the drawn rows differ under tmux:\n{}",
            rows_on.join("\n")
        );

        let uploads_off = off.take_image_uploads();
        let uploads_on = on.take_image_uploads();
        assert!(!uploads_off.is_empty(), "{name}: nothing was uploaded");
        assert_eq!(
            uploads_on.len(),
            uploads_off.len(),
            "{name}: a different number of uploads"
        );
        for (i, (wrapped, direct)) in uploads_on.iter().zip(uploads_off.iter()).enumerate() {
            assert!(
                wrapped.starts_with(b"\x1bPtmux;"),
                "{name}: upload {i} under tmux is not DCS-wrapped"
            );
            assert!(
                !direct.starts_with(b"\x1bPtmux;"),
                "{name}: upload {i} on a direct terminal is DCS-wrapped"
            );
            assert_eq!(
                unwrap_tmux(wrapped),
                *direct,
                "{name}: upload {i} differs beyond its DCS wrapping"
            );
        }
    }
}
