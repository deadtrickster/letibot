//! Whether one door can take a system message AFTER the conversation has started.
//!
//! A `TranscriptItem::System` that is not the first item is a real instruction - the summary
//! turn's, a `/models` update, a restart notice - and the daemon appends it rather than rewriting
//! message 0, because rewriting the head of a long conversation costs a full cold re-prefill.
//! Whether those words may be SENT as `{"role": "system"}` is the DOOR's fact and not the
//! transcript's:
//!
//! - OpenAI's chat-completions API takes a system message anywhere in the list, so a door on it
//!   keeps what it has always sent ([`MidSystem::Native`]).
//! - Anthropic's messages API has `system` at the top level only, and Google's GenAI has no
//!   system role at all: on those, the words go in a user turn ([`MidSystem::AsUser`]).
//! - A server that renders the conversation with the model's OWN chat template answers a later
//!   system message with a `500` no retry can lift - Qwen's template raises
//!   `System message must be at the beginning.` Measured on lab2x1: 355 messages, `[0]` the
//!   system prompt, the summary turn's instruction appended at the end, and six identical
//!   refusals in 32 s.
//!
//! Three sources decide it, in this order: a refusal that named the template rule (the server
//! proved it, so the flip holds for the rest of the daemon's life); the operator's `mid_system`
//! in `[provider.<name>]`, for a door they know better than this build does; and the default the
//! protocol - or, on a door the operator hosts, its own `/props` chat template - implies.

use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, OnceLock};

use letibot_transcript::{SystemOrigin, TranscriptItem};

use crate::presets::Protocol;

/// How a system item that is not the first is sent on one door.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MidSystem {
    /// `{"role": "system"}` where it sits: the chat-completions list takes one anywhere.
    Native,
    /// The harness's own words in a user turn: the only shape a template-rendered server, the
    /// messages API and GenAI accept.
    AsUser,
}

impl MidSystem {
    /// `native` / `as_user`, as `providers.toml` spells them.
    pub fn parse(word: &str) -> Option<MidSystem> {
        match word.trim() {
            "native" => Some(MidSystem::Native),
            "as_user" => Some(MidSystem::AsUser),
            _ => None,
        }
    }

    /// The word `providers.toml` uses, which is also the one a sentence may quote back.
    pub fn word(self) -> &'static str {
        match self {
            MidSystem::Native => "native",
            MidSystem::AsUser => "as_user",
        }
    }

    /// What the protocol itself takes, before any door says otherwise.
    pub fn default_for(protocol: Protocol) -> MidSystem {
        match protocol {
            // The list carries the role, and every door on it has sent one since the tree had
            // doors: left alone, because a metered chat door answering a system message with a 500
            // is a fault to report, not a shape to change.
            Protocol::ChatCompletions => MidSystem::Native,
            // The Responses API's input items take a `developer` role in the list.
            Protocol::Responses => MidSystem::Native,
            // `system` is a top-level field on the messages API, and an item in the list is not a
            // place a role can go.
            Protocol::AnthropicMessages => MidSystem::AsUser,
            // GenAI has one `systemInstruction` and no system role at all.
            Protocol::GenAi => MidSystem::AsUser,
        }
    }

    /// Whether a protocol can send the role at all: `false` refuses `mid_system = "native"` on a
    /// door whose wire has nowhere to put it, rather than taking an instruction and ignoring it.
    pub fn protocol_takes_it(protocol: Protocol) -> bool {
        !matches!(protocol, Protocol::AnthropicMessages | Protocol::GenAi)
    }

    /// What a llama-server's own chat template does with a system message that is not the first.
    ///
    /// Read off the template text, because that is what the server will render: a template that
    /// raises for one is a door that must be sent [`MidSystem::AsUser`]. Two shapes are known -
    /// Qwen's own sentence, and a `raise_exception` whose guarding `{%- if %}` tests the role,
    /// which is the same rule written without that phrase.
    ///
    /// A door whose server reports a template answers [`MidSystem::AsUser`] whatever this says: a
    /// template that takes a later system message still places the leading block and the tools
    /// the server attaches to it, and the server pins its preamble checkpoint at that block's end.
    /// See [`crate::openai::OpenAiProvider::mid_system`].
    pub fn for_a_template(template: &str) -> MidSystem {
        let t = template.to_ascii_lowercase();
        if t.contains("must be at the beginning") {
            return MidSystem::AsUser;
        }
        // The raise is a template's own branch, so the nearest `{%- if %}` above it is the guard
        // that chose it. Not a Jinja parser: one level, which is where a role test sits.
        let mut guard = "";
        for line in t.lines() {
            let line = line.trim();
            if line.contains("{%") && line.contains("if ") {
                guard = line;
            }
            if line.contains("raise_exception")
                && guard.contains("role")
                && (guard.contains("system") || guard.contains("developer"))
            {
                return MidSystem::AsUser;
            }
        }
        MidSystem::Native
    }
}

/// Whether the transcript's first row IS the system prompt, so a door may leave its own prompt
/// string out of the request in favour of it.
///
/// The ORIGIN is the fact and the position is not. `SystemOrigin::Bootstrap` is the row a resumed
/// or imported transcript carries as message 0 — the type's own words are "the system prompt the
/// session opened with; part of the stable prefix". Every note the harness writes at the head of a
/// NEW transcript is `SystemOrigin::Update`, which the type defines as "a later change, appended
/// after the cached history": a compaction's summary, a prune, a re-seat, and the `system` message
/// an HTTP caller sends to this daemon's own head (`harnessd::httphead`).
///
/// Reading the position instead cost both things that rule was written to protect. The note stays
/// row 1 for the rest of the session, so the harness's instructions left every later request; and
/// the request's head moved off the prefix it shares with every other turn to text only this
/// session has. On darwin (R488) the divergence landed at token 25 718 of 248 940 — the end of the
/// tool preamble — so a fork re-prefilled the whole conversation, and 86 of them cost about 2.4
/// GPU-hours on the box that answers the operator's own heads.
pub fn leads_with_the_prompt(items: &[TranscriptItem]) -> bool {
    matches!(
        items.first(),
        Some(TranscriptItem::System {
            origin: SystemOrigin::Bootstrap,
            ..
        })
    )
}

/// What this process has learned about its doors, for the daemon's life: the flips a refusal
/// earned, and the `/props` answers already read. Keyed by the door's name, which is what an
/// operator writes in `providers.toml` and what a warning can quote.
#[derive(Default)]
struct Doors {
    flipped: HashSet<String>,
    probed: HashMap<String, MidSystem>,
}

fn doors() -> &'static Mutex<Doors> {
    static DOORS: OnceLock<Mutex<Doors>> = OnceLock::new();
    DOORS.get_or_init(|| Mutex::new(Doors::default()))
}

fn held<F, T>(f: F) -> T
where
    F: FnOnce(&mut Doors) -> T,
{
    let mut doors = doors().lock().unwrap_or_else(|e| e.into_inner());
    f(&mut doors)
}

/// Record that this door refused a system message after the conversation's start, and answer
/// whether THIS call is what learned it - which is what makes the warning said once.
pub fn flip(door: &str) -> bool {
    held(|d| d.flipped.insert(door.to_string()))
}

/// Has this door been flipped by a refusal? The server proved it, so it outranks the setting.
pub fn flipped(door: &str) -> bool {
    held(|d| d.flipped.contains(door))
}

/// Remember what a door's own `/props` template implied, read ONCE for the daemon's life. The
/// first answer stands: two sessions opening together may both probe, and neither may overwrite
/// what the other saw.
pub fn remember(door: &str, mid: MidSystem) -> MidSystem {
    held(|d| *d.probed.entry(door.to_string()).or_insert(mid))
}

/// What a door's template implied, when it has been asked.
pub fn recall(door: &str) -> Option<MidSystem> {
    held(|d| d.probed.get(door).copied())
}

/// Forget everything learned about `door`. For tests, which share this process with every other
/// test in their binary: one door name per test is the rule, and this is the way back if not.
#[cfg(test)]
pub fn forget(door: &str) {
    held(|d| {
        d.flipped.remove(door);
        d.probed.remove(door);
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presets::ALL;

    /// The shipped Qwen template, verbatim: the one that raised on lab2x1.
    const QWEN: &str = include_str!("../../dialect-qwen/template/qwen3.8-flash-next.jinja");

    #[test]
    fn the_protocols_that_have_nowhere_to_put_a_system_role_say_so() {
        assert_eq!(
            MidSystem::default_for(Protocol::ChatCompletions),
            MidSystem::Native
        );
        assert_eq!(
            MidSystem::default_for(Protocol::Responses),
            MidSystem::Native
        );
        assert_eq!(
            MidSystem::default_for(Protocol::AnthropicMessages),
            MidSystem::AsUser
        );
        assert_eq!(MidSystem::default_for(Protocol::GenAi), MidSystem::AsUser);
        assert!(MidSystem::protocol_takes_it(Protocol::ChatCompletions));
        assert!(!MidSystem::protocol_takes_it(Protocol::AnthropicMessages));
        assert!(!MidSystem::protocol_takes_it(Protocol::GenAi));
    }

    /// The template that caused the report, read as it is written: Qwen raises, so a door
    /// serving it may not be sent a later system message.
    #[test]
    fn the_shipped_qwen_template_is_read_as_refusing_it() {
        assert_eq!(MidSystem::for_a_template(QWEN), MidSystem::AsUser);
        // And the same rule said without Qwen's sentence: a raise guarded by a role test.
        let other = "{%- for m in messages %}\n\
                     {%- if m.role == 'system' and not loop.first %}\n\
                     {{- raise_exception('no') }}\n\
                     {%- endif %}\n\
                     {%- endfor %}";
        assert_eq!(MidSystem::for_a_template(other), MidSystem::AsUser);
    }

    /// A template that takes a system message wherever it sits - and one that raises about a
    /// system message for another reason - keep the door native: a false `as_user` silently
    /// re-shapes every conversation on a door that never had the problem.
    #[test]
    fn a_template_that_takes_one_and_one_that_raises_for_another_reason_stay_native() {
        let chatml = "{%- for m in messages %}{{'<|im_start|>' + m.role}}\
                      {%- if m.role == 'system' %}{{ m.content }}{%- endif %}\
                      {%- endfor %}";
        assert_eq!(MidSystem::for_a_template(chatml), MidSystem::Native);
        // Qwen's own image branch raises about a system message and is NOT this rule.
        let images = "{%- if is_system_content %}\n\
                      {{- raise_exception('System message cannot contain images.') }}\n\
                      {%- endif %}";
        assert_eq!(MidSystem::for_a_template(images), MidSystem::Native);
        assert_eq!(MidSystem::for_a_template(""), MidSystem::Native);
    }

    /// The flip is the daemon's, not a session's: it holds for every later request on that door,
    /// and it is learned ONCE, which is what makes the warning once.
    #[test]
    fn a_flip_is_learned_once_and_held_for_the_daemon() {
        let door = "mid-system-flip-test";
        forget(door);
        assert!(!flipped(door));
        assert!(flip(door), "the first refusal is the one that learns it");
        assert!(flipped(door));
        assert!(!flip(door), "a second refusal is the same fact");
        assert!(
            !flipped("mid-system-some-other-door"),
            "a flip leaked to another door"
        );
        forget(door);
    }

    /// A `/props` answer is read once and never overwritten by a later one.
    #[test]
    fn a_probed_template_is_remembered_and_the_first_answer_stands() {
        let door = "mid-system-probe-test";
        forget(door);
        assert_eq!(recall(door), None);
        assert_eq!(
            remember(door, MidSystem::AsUser),
            MidSystem::AsUser,
            "the first answer is returned"
        );
        assert_eq!(recall(door), Some(MidSystem::AsUser));
        assert_eq!(
            remember(door, MidSystem::Native),
            MidSystem::AsUser,
            "a second probe overwrote what the door already said"
        );
        forget(door);
    }

    /// The words `providers.toml` takes, and every built-in door's default round-trips through
    /// them - so a door listed in `--help` is a door whose default a file can also state.
    #[test]
    fn the_words_are_the_ones_a_file_writes() {
        assert_eq!(MidSystem::parse("native"), Some(MidSystem::Native));
        assert_eq!(MidSystem::parse("as_user"), Some(MidSystem::AsUser));
        assert_eq!(MidSystem::parse(" as_user\n"), Some(MidSystem::AsUser));
        assert_eq!(MidSystem::parse("user"), None);
        assert_eq!(MidSystem::parse(""), None);
        assert_eq!(MidSystem::Native.word(), "native");
        assert_eq!(MidSystem::AsUser.word(), "as_user");
        for preset in ALL {
            let default = MidSystem::default_for(preset.protocol);
            assert_eq!(
                MidSystem::parse(default.word()),
                Some(default),
                "{}",
                preset.name
            );
        }
    }

    /// A `Bootstrap` row at the head is the prompt and takes its place. A fork's note at the head
    /// is not: it is an `Update`, and the prompt keeps the head.
    #[test]
    fn only_a_bootstrap_row_at_the_head_is_the_prompt() {
        let note = |origin: SystemOrigin| {
            vec![
                TranscriptItem::System {
                    text: "Earlier conversation is replaced by this summary.".into(),
                    origin,
                },
                TranscriptItem::User {
                    speaker: Default::default(),
                    parts: vec![letibot_transcript::UserPart::Text { text: "go".into() }],
                },
            ]
        };
        assert!(
            leads_with_the_prompt(&note(SystemOrigin::Bootstrap)),
            "a resumed transcript's message 0 is the prompt"
        );
        assert!(
            !leads_with_the_prompt(&note(SystemOrigin::Update)),
            "a compaction note is row 1 of a new transcript and is not the prompt"
        );
        assert!(
            !leads_with_the_prompt(&[]),
            "an empty transcript leads with nothing"
        );
        assert!(
            !leads_with_the_prompt(&[TranscriptItem::User {
                speaker: Default::default(),
                parts: vec![letibot_transcript::UserPart::Text { text: "go".into() }],
            }]),
            "and neither does an operator's row"
        );
    }
}
