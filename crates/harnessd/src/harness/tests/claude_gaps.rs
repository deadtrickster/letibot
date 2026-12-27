//! What a Claude Code session carries that is not plain words. The fake `claude` answers.

use super::claude_children::a_box_with_claude;
use super::*;
use crate::claude_engine::Engine;
use letibot_tools::mode::Mode;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

struct Seat {
    h: Harness,
    bin: PathBuf,
    workspace: PathBuf,
    _own: OwnBox,
}

impl Seat {
    fn new(tag: &str, mode: Mode) -> Seat {
        let (own, bin) = a_box_with_claude(tag);
        let mut cfg = Config::for_this_box(own.workspace());
        cfg.mode = mode;
        cfg.session_id = format!("s-gaps-{tag}");
        cfg.store = Some(own.workspace().join("sessions.db"));
        cfg.notes_home = Some(own.notes().to_path_buf());
        cfg.providers_file = Some(own.providers().to_path_buf());
        cfg.web_search = None;
        cfg.engine = Engine::Claude;
        let parts = Parts::load(&cfg).expect("the byte vocabulary needs no file");
        let registry = letibot_sessionlog::registry::Registry::new();
        registry
            .create(cfg.session_id.clone(), "", crate::Sessions::wiring(&cfg))
            .expect("a fresh registry has no session by that name");
        let hub = registry.new_hub(cfg.session_id.clone());
        let h = Harness::open_with_registry(&parts, cfg, hub, None, None, registry)
            .expect("the session opens");
        Seat {
            h,
            bin,
            workspace: own.workspace().to_path_buf(),
            _own: own,
        }
    }

    fn turn(&mut self, parts: Vec<UserPart>) -> Reply {
        self.h
            .session
            .append_items(
                &self.h.engine,
                &[TranscriptItem::User {
                    speaker: letibot_transcript::Speaker::Operator,
                    parts,
                }],
                &mut letibot_turn::events::NullSink,
            )
            .expect("the words append");
        self.h.claude_rounds().expect("the fake answers the turn")
    }

    /// Every line the fake was written, oldest first.
    fn written(&self) -> Vec<Value> {
        std::fs::read_to_string(self.bin.join("stdin"))
            .unwrap_or_default()
            .lines()
            .map(|l| serde_json::from_str(l).expect("a stream-json line"))
            .collect()
    }

    fn content(&self, nth: usize) -> Vec<Value> {
        let users: Vec<Value> = self
            .written()
            .into_iter()
            .filter(|v| v["type"] == "user")
            .collect();
        users[nth]["message"]["content"]
            .as_array()
            .expect("content blocks")
            .clone()
    }
}

fn words(text: &str) -> UserPart {
    UserPart::Text { text: text.into() }
}

fn picture(media_type: &str, data_ref: &str) -> UserPart {
    UserPart::Image {
        media_type: media_type.into(),
        data_ref: data_ref.into(),
    }
}

/// `bytes` in a blob store of this test's own, by the reference a row names it with.
fn stored(at: &Path, bytes: &[u8]) -> String {
    let root = at.join("blobs");
    letibot_transcript::blob::register_root(&root);
    let put = letibot_blob::Store::open(&root)
        .put(bytes, letibot_blob::Hints::default())
        .expect("the blob is stored");
    letibot_transcript::blob::data_ref_of(&put.id)
}

/// Pictures go after the words, in order, as base64 image blocks: inline or from the blob store.
#[test]
fn pictures_reach_claude_code_as_image_blocks() {
    let mut s = Seat::new("pictures", Mode::ALLOW_ALL_HERE);
    let png = letibot_transcript::testing::png(4, 4);
    let base64 = letibot_transcript::media::encode_base64(&png);
    let blob = stored(&s.workspace, &png);
    s.turn(vec![
        words("what is this?"),
        picture("image/png", &format!("data:image/png;base64,{base64}")),
        picture("image/png", &blob),
    ]);
    let image = json!({"type": "image",
        "source": {"type": "base64", "media_type": "image/png", "data": base64}});
    assert_eq!(
        s.content(0),
        vec![
            json!({"type": "text", "text": "what is this?"}),
            image.clone(),
            image.clone()
        ]
    );
    // A picture with no words is a turn of its own, with no empty text block.
    s.turn(vec![picture("image/png", &blob)]);
    assert_eq!(s.content(1), vec![image]);
}

/// A picture Claude Code cannot take is left out, and one row says so to both the operator and the
/// model; the pictures beside it still go.
#[test]
fn a_picture_too_big_or_of_another_type_is_a_row_and_the_rest_go() {
    let mut s = Seat::new("too-big", Mode::ALLOW_ALL_HERE);
    let big = stored(&s.workspace, &vec![7u8; 21 * 1024 * 1024]);
    let small = stored(&s.workspace, &letibot_transcript::testing::png(4, 4));
    s.turn(vec![
        words("compare"),
        picture("image/png", &big),
        picture("image/tiff", &small),
        picture("image/png", &small),
    ]);
    let sent = s.content(0);
    let images = sent.iter().filter(|b| b["type"] == "image").count();
    assert_eq!(images, 1, "only the one that fits: {}", sent.len());
    let told = sent[0]["text"].as_str().expect("the context block");
    let row = "[picture 1 was not sent to Claude Code: 21.0 MiB, and it takes up to 20 MiB]\n\
               [picture 2 was not sent to Claude Code: it takes png, jpeg, gif and webp, not \
               image/tiff]";
    assert!(told.ends_with(row), "{told}");
    let rows = s.h.items();
    let shown = rows
        .iter()
        .filter(|i| matches!(i, TranscriptItem::User { parts, .. } if parts == &vec![words(row)]));
    assert_eq!(shown.count(), 1, "the row is the transcript's too");
}
