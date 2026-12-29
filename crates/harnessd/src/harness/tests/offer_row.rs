//! A display-only offer row adds nothing to the prompt; an offer line the model is sent is a row that
//! stays, so the next round is a delta.

use super::*;
use letibot_transcript::offer::Offered;
use letibot_transcript::{OfferKind, TranscriptItem};

fn offer() -> TranscriptItem {
    TranscriptItem::Offer {
        kind: OfferKind::Skill,
        title: "skill offered: rust-skills (0.41) · loaded".into(),
        body: "Run clippy.".into(),
    }
}

fn config(dir: &std::path::Path, id: &str, gguf: std::path::PathBuf) -> Config {
    let mut cfg = Config::for_this_box(dir);
    cfg.dialect = crate::Dialect::Qwen;
    cfg.store = Some(dir.join("sessions.db"));
    cfg.session_id = id.into();
    cfg.vocab_gguf = Some(gguf);
    cfg
}

fn offers_in(h: &Hub) -> Vec<usize> {
    h.snapshot()
        .items
        .iter()
        .enumerate()
        .filter(|(_, i)| matches!(i.item, Some(TranscriptItem::Offer { .. })))
        .map(|(n, _)| n)
        .collect()
}

#[test]
fn an_offer_row_adds_no_tokens_and_is_replayed_after_a_reopen() {
    let Some(gguf) = crate::vocab_gguf() else {
        return;
    };
    let dir = letibot_sessionlog::testing::scratch_root().join(format!(
        "offer-row-{}-{}",
        std::process::id(),
        letibot_sessionlog::event::now_ms()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let id = "s-offer-row";
    let cfg = config(&dir, id, gguf.clone());
    let parts = Parts::load(&cfg).expect("the vocabulary loads");
    let hub = Hub::new(id);
    let mut h = Harness::open(&parts, cfg, hub.clone()).expect("the session opens");
    h.note_to_model("first").expect("a row");
    let tokens = h.session.ledger.len();
    let before = h.items().len();
    let mut staged = vec![offer()];
    h.append_offer_rows(&mut staged).expect("the row is filed");
    assert!(staged.is_empty());
    h.note_to_model("second").expect("a row after it");
    assert_eq!(h.items().len(), before + 2);
    assert!(
        h.session.ledger.len() > tokens,
        "the second note renders tokens"
    );
    let after_offer = h.session.ledger.rows()[before].tok_len;
    assert_eq!(after_offer, 0, "the offer row renders no token");
    assert_eq!(offers_in(&hub), vec![before], "live, at its position");
    drop(h);

    let cfg = config(&dir, id, gguf);
    let parts = Parts::load(&cfg).expect("the vocabulary loads");
    let hub = Hub::new(id);
    let h = Harness::open(&parts, cfg, hub.clone()).expect("the session reopens");
    let at = h
        .items()
        .iter()
        .position(|i| matches!(i, TranscriptItem::Offer { .. }));
    assert!(at.is_some(), "the store kept the row");
    assert_eq!(offers_in(&hub).len(), 1, "a head attaching later has it");
    let _ = std::fs::remove_dir_all(&dir);
}

fn offer_lines(h: &Harness) -> usize {
    h.items()
        .iter()
        .filter(|i| Offered::of(i).is_some())
        .count()
}

/// The request that carried an offer is the prefix of the next one.
#[test]
fn a_round_after_an_offer_is_a_delta() {
    use letibot_provider::delta_turns::Turn;
    let dir = letibot_sessionlog::testing::scratch("offer-delta");
    let _ = std::fs::remove_dir_all(&dir);
    let skill = dir.join(".letibot/skills/latex-presentation");
    std::fs::create_dir_all(&skill).unwrap();
    std::fs::write(
        skill.join("SKILL.md"),
        "---\nname: latex-presentation\ndescription: beamer slides for a talk\n\
         keywords: latex, beamer, slides, talk\n---\none idea to a frame\n",
    )
    .unwrap();
    let mut cfg = Config::for_this_box(&dir);
    cfg.dialect = crate::Dialect::Qwen;
    cfg.session_id = "s-offer-delta".into();
    cfg.vocab_gguf = None;
    at_always_ask(&mut cfg);
    let parts = Parts::load(&cfg).expect("the byte vocabulary loads");
    let mut h = Harness::open(&parts, cfg, Hub::new("s-offer-delta")).expect("opens");
    let door = letibot_provider::testing::delta_door::start();
    let outcomes = Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen = outcomes.clone();
    h.provider = Some(Box::new(super::rolling::delta_provider(
        &door,
        dir.join("chain.json"),
        true,
        Some(Arc::new(move |t: &Turn| {
            seen.lock().unwrap().push(t.outcome.word())
        })),
    )));

    h.submit_operator("make latex beamer slides for the offsite talk")
        .expect("the offered round");
    h.submit_operator("thanks, that is all")
        .expect("the round after it");

    let posted = door.posted();
    assert!(
        posted[0].body["messages"]
            .to_string()
            .contains("[skill offer]"),
        "the fixture earned no offer, so it proves nothing: {posted:#?}"
    );
    assert_eq!(*outcomes.lock().unwrap(), ["no_state", "hit"]);
    assert_eq!(posted[1].previous.as_deref(), Some(posted[0].id.as_str()));
    assert_eq!(offer_lines(&h), 1);
    let o = h.items().iter().find_map(Offered::of).expect("the card");
    assert_eq!(
        (o.offer, o.target.as_str()),
        (OfferKind::Skill, "latex-presentation")
    );
    assert!(o.body.contains("one idea to a frame"), "{o:?}");
    let sent = format!("{:?}", posted.iter().map(|p| &p.body).collect::<Vec<_>>());
    assert!(
        !sent.contains("one idea to a frame") && !sent.contains("skill offered:"),
        "the card's metadata was sent to the model: {sent}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// A round asked again before any answer composes the same offer, and files it once.
#[test]
fn an_offer_line_no_answer_followed_is_not_filed_twice() {
    let dir = letibot_sessionlog::testing::scratch("offer-once");
    std::fs::create_dir_all(&dir).unwrap();
    let mut cfg = Config::for_this_box(&dir);
    cfg.dialect = crate::Dialect::Qwen;
    cfg.session_id = "s-offer-once".into();
    cfg.vocab_gguf = None;
    let parts = Parts::load(&cfg).expect("the byte vocabulary loads");
    let mut h = Harness::open(&parts, cfg, Hub::new("s-offer-once")).expect("opens");
    let line = Offered {
        offer: OfferKind::Skill,
        target: "rust-skills".into(),
        title: "skill offered: rust-skills (0.41)".into(),
        score: 0.41,
        body: String::new(),
    }
    .row("[skill offer] `rust-skills` looks relevant".into());
    h.file_offer_lines(vec![line.clone()]).expect("filed");
    h.note_to_model("Your reply was all reasoning.")
        .expect("the nudge");
    h.file_offer_lines(vec![line]).expect("asked again");
    assert_eq!(offer_lines(&h), 1);
    let _ = std::fs::remove_dir_all(&dir);
}
