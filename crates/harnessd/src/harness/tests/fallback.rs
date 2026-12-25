//! The turn a fallback owes: armed where the refusal is, taken once by the tail, and never started over a stop the
//! operator pressed. `model_switch_at_turn_end.rs` measures the whole of it end to end; what belongs here is the part a
//! daemon cannot make deterministic, an interrupt arriving between the refusal and the tail's take.

use super::*;
use crate::harness::door_limits::{self, Kept};

/// One at a time: the out-of-balance marks are process-wide, and this file both sets and clears them.
static ONE_AT_A_TIME: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn alone() -> std::sync::MutexGuard<'static, ()> {
    let guard = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    door_limits::forget_daemon_wide_limits();
    guard
}

/// The refusal that moved the session, in the shape the mark keeps it.
fn said_1113() -> Kept {
    Kept {
        status: 429,
        body: "余额不足或无可用资源包,请充值 (1113)".into(),
        at_ms: letibot_sessionlog::event::now_ms(),
    }
}

/// A session on `glm-coding` — the fallback door — with a `providers.toml` that also holds the door
/// a `[fallback]` move came off. Nothing listens on either address; no round is taken here.
fn a_session_on_the_fallback_door(id: &str) -> Option<(Harness, std::path::PathBuf)> {
    let gguf = crate::vocab_gguf()?;
    let dir =
        letibot_sessionlog::testing::scratch_root().join(format!("{id}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("the scratch directory");
    let providers = dir.join("providers.toml");
    std::fs::write(
        &providers,
        "# Written by fallback.rs. Nothing here is the operator's file.\n\
         [glm]\nkey = \"k\"\nurl = \"http://127.0.0.1:9/v1/chat/completions\"\nwindow = 131072\n\n\
         [glm-coding]\nkey = \"k\"\nurl = \"http://127.0.0.1:10/v1/chat/completions\"\nwindow = 131072\n",
    )
    .expect("the fixture's providers");
    let mut cfg = Config::for_this_box(&dir);
    cfg.dialect = crate::Dialect::Qwen;
    cfg.session_id = id.into();
    cfg.vocab_gguf = Some(gguf);
    cfg.providers_file = Some(providers);
    let parts = Parts::load(&cfg).expect("the vocabulary loads");
    let mut h = Harness::open(&parts, cfg, Hub::new(id)).expect("the session opens");
    h.set_provider(Some(crate::config::ProviderConfig {
        name: "glm-coding".into(),
        model: Some("glm-5.4".into()),
        api_key: None,
        thinking: false,
    }))
    .expect("onto the fallback door");
    Some((h, dir))
}

/// The way home a `[fallback]` move leaves open, asked again at a turn boundary: it does NOT end
/// while the door it left is still marked as unable to pay, it ends when a call on that account
/// answers, and a model the operator chose ends it without waiting for either.
#[test]
fn a_fallback_move_ends_when_the_door_it_left_answers_again() {
    let _alone = alone();
    let Some((mut h, dir)) = a_session_on_the_fallback_door("s-fallback-home") else {
        return;
    };
    let home = "glm/glm-4.6";
    h.fallback_home = Some(home.into());

    // Still marked out: the move stands, and the session keeps the door that answers it.
    door_limits::note_out_of_balance("glm", said_1113());
    h.reconsider_the_fallback_home();
    assert_eq!(
        h.model_name(),
        "glm-coding/glm-5.4",
        "the session went home to a door still marked as unable to pay"
    );
    assert_eq!(
        h.fallback_home.as_deref(),
        Some(home),
        "the way home was given up on while the door was still out"
    );

    // A call on the account answered. The mark is gone, and the turn decided now is decided again.
    door_limits::forget_daemon_wide_limits();
    h.reconsider_the_fallback_home();
    assert_eq!(h.model_name(), home, "the way home was not taken");
    assert_eq!(h.fallback_home, None, "a taken way home was left armed");
    let said: Vec<String> = h
        .hub
        .warnings()
        .iter()
        .filter(|w| w.code == "fallback_home")
        .map(|w| w.detail.clone())
        .collect();
    assert_eq!(
        said.len(),
        1,
        "the move ended and the operator was told nothing about it: {:?}",
        h.hub.warnings()
    );

    // Already home, nothing to undo: the way home is cleared and no second move is made.
    h.fallback_home = Some(home.into());
    h.reconsider_the_fallback_home();
    assert_eq!(h.model_name(), home);
    assert_eq!(
        h.fallback_home, None,
        "a way home to the door already answering was kept"
    );

    // And a model the operator chose ends the way home at once: the lift undoes only what a
    // refusal forced, never what a person picked.
    h.fallback_home = Some(home.into());
    h.note_a_pick("glm-coding/glm-5.4");
    assert_eq!(
        h.fallback_home, None,
        "a pick the operator made was left under a forced way home"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// A harness over a fresh store in its own scratch directory, or `None` when this box has no
/// vocabulary GGUF.
fn a_harness(id: &str) -> Option<(Harness, std::path::PathBuf)> {
    let gguf = crate::vocab_gguf()?;
    let dir =
        letibot_sessionlog::testing::scratch_root().join(format!("{id}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("the scratch directory");
    let mut cfg = Config::for_this_box(&dir);
    cfg.dialect = crate::Dialect::Qwen;
    cfg.session_id = id.into();
    cfg.vocab_gguf = Some(gguf);
    let parts = Parts::load(&cfg).expect("the vocabulary loads");
    let h = Harness::open(&parts, cfg, Hub::new(id)).expect("the session opens");
    Some((h, dir))
}

/// One fallback, one continuation, and none over the operator's stop. A notice taken twice would
/// open a turn nobody asked for, and a continuation started over an interrupt would be aborted by
/// it or ignore it.
#[test]
fn a_fallback_continuation_is_taken_once_and_never_over_a_stop() {
    let Some((mut h, dir)) = a_harness("s-fallback-continuation") else {
        return;
    };
    let notice = "[fallback] glm-coding/glm-5.3 refused (http 429); continuing this task on \
                  glm/glm-4.6."
        .to_string();

    // A turn that fell back owes exactly one turn, and the notice is spent when it is taken.
    h.fallback_continuation = Some(notice.clone());
    assert_eq!(
        h.take_fallback_continuation().as_deref(),
        Some(notice.as_str()),
        "the continuation the fallback earned was not taken"
    );
    assert!(
        h.take_fallback_continuation().is_none(),
        "the same fallback opened a second turn"
    );

    // And nothing is started over a stop. The interrupt arrived after the failed turn's last
    // round, so no round of it would act on it - but starting a turn on top of it is either a
    // turn aborted at its first delta or, worse, their stop ignored.
    h.fallback_continuation = Some(notice.clone());
    h.hub.submit(
        letibot_sessionlog::hub::DAEMON_SUBMITTER,
        "stop-1",
        0,
        letibot_sessionlog::hub::CommandKind::Interrupt {
            reason: "the operator stopped this turn".into(),
            by: letibot_sessionlog::stop::StopCause::Person,
        },
    );
    assert!(
        h.hub.has_queued_interrupt(),
        "the stop was not queued, so this measured nothing"
    );
    assert!(
        h.take_fallback_continuation().is_none(),
        "a continuation was started over the operator's interrupt"
    );
    assert!(
        h.take_fallback_continuation().is_none(),
        "and the notice was left armed, so some LATER turn would have opened one"
    );

    let _ = std::fs::remove_dir_all(&dir);
}
