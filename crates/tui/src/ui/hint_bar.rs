//! The hint bar: the keys that do something right now. This head's half is generated from the tables
//! its keys are dispatched from, so the bar cannot name a key that does something else; rano's cards
//! and editor pane keep rano's own sentences, pinned by tag.

use crate::app::*;
use crate::ui::panes::picker::{MODEL_BAR, SETTING_BAR};
use rano::agent::hint_bar::{HintBar, HintMode, centred};
use rano::render::Line;
use rano::style::Role;

/// One of the conversation's chords, as the bar names it - read from the table its dispatch
/// reads where there is one, so neither can name a key the other does not act on.
pub(crate) enum Chord {
    /// A key that opens a surface: the chord and the key are `Surface::chord`'s.
    Surface(Surface, &'static str),
    /// A key that flips a switch: `Show::chord`'s.
    Show(Show),
    /// One of the head's own keys, by the KEY: the word and the words are `bindings::OWN`'s, so a
    /// key renamed there is renamed here and a row the table has not got is left off the bar.
    Own(Key),
    /// A verb typed into the composer, and its own words: nothing here is a key.
    Verb(&'static str, &'static str),
}

/// The conversation's chords, in the order the bar names them. The bar is over capacity at
/// 80 columns by construction and keeps its head, so the order is a ranking: the panes and the
/// reflexes first, `/help` - the index - last.
pub(crate) const CONVERSATION: &[Chord] = &[
    Chord::Surface(Surface::Picker, "sessions"),
    // Second, because finding a word in what is on the screen is the reflex the bar is for.
    Chord::Own(Key::CtrlF),
    Chord::Own(Key::CtrlN),
    Chord::Surface(Surface::Todos, "todos"),
    Chord::Surface(Surface::Subagents, "subagents"),
    Chord::Show(Show::Thinking),
    // `ctrl-v` and `/t` are adjacent on purpose: they are the two things a reader
    // confuses, so the bar states both - one result against all of them. The clipboard's
    // picture is `cmd-v`'s and is no longer this key's first step, so the bar does not say so.
    Chord::Own(Key::CtrlV),
    Chord::Verb("/t", "all tool rows"),
    // A notice line's details from the keyboard: the click's other half.
    Chord::Own(Key::AltN),
    Chord::Surface(Surface::Jobs, "jobs"),
    Chord::Own(Key::CtrlP),
    Chord::Verb("/help", ""),
];

/// The editor pane's own keys while the composer has the keyboard: the pane is on the screen and
/// nothing else says how to reach, close or zoom it. `ctrl-x` is rano's `exit` once `alt-i` crossed.
pub(crate) const PANE_KEYS: &str = "alt-i focus · ctrl-x close · alt-m zoom";

impl App {
    /// The conversation's half of the bar, from [`CONVERSATION`].
    pub(crate) fn conversation_hint(&self) -> String {
        CONVERSATION
            .iter()
            .filter_map(|c| match c {
                Chord::Surface(s, says) => s.chord().map(|(key, _)| format!("{key} {says}")),
                Chord::Show(s) => s.chord().map(|(key, _)| format!("{key} {}", s.name())),
                Chord::Own(k) => {
                    let (word, says) = (crate::app::key_word(k)?, crate::app::own_says(k)?);
                    Some(format!("{word} {says}"))
                }
                Chord::Verb(word, "") => Some(word.to_string()),
                Chord::Verb(word, says) => Some(format!("{word} {says}")),
            })
            .collect::<Vec<_>>()
            .join(" · ")
    }

    /// The open decision's half of the bar - this head's, not rano's `Deciding` tail: a row number
    /// marks the row and Enter answers. The ladder's sentence comes from the card, so the bar and
    /// the card cannot spell the keys two ways.
    pub(crate) fn deciding_tail(&self) -> String {
        let put_away = crate::ui::cards::decision::put_away_hint();
        match self.open.first() {
            Some(d) => format!("{} · {put_away}", self.ladder_hint(d).trim()),
            None => put_away.to_string(),
        }
    }

    /// The bar of a card that owns the keyboard: the tail, and whether the composer's
    /// half stays (only the todo card types into the composer). Which card is up is
    /// [`App::card_up`]'s answer, so this bar, `App::key` and `App::focused_surface` read one list.
    pub(crate) fn card_hint(&self) -> Option<(String, bool)> {
        use crate::app::Card;
        let put_away = crate::ui::cards::decision::put_away_hint();
        let (tail, composer) = match self.card_up()? {
            Card::ModeConfirm => (
                "y or enter confirms · n refuses · esc puts it away".to_string(),
                false,
            ),
            Card::Secret => (
                "type the password · enter gives it · ctrl-c refuses · esc puts it away"
                    .to_string(),
                false,
            ),
            Card::TermAsk => (
                "y ends it · any other key keeps it running".to_string(),
                false,
            ),
            Card::Prompt => (
                format!("type the line · enter sends it · {put_away}"),
                false,
            ),
            Card::KeyAsk => (crate::i18n::t("setup.hint.key_ask").to_string(), false),
            Card::TodoDraft => (
                "tab next field · enter adds it · esc cancels".to_string(),
                true,
            ),
        };
        Some((tail, composer))
    }

    /// The bottom bar: what the keys do, right now. The composer owns the first half and changes it
    /// after the first Esc or Ctrl+C, which is how anyone finds out a double-tap exists; the head
    /// owns the second half, which is its own keys.
    pub(crate) fn hint_bar(&self, w: usize) -> String {
        // The editor's own half is about the composer's double-taps, and while the quit card is up
        // there is no double-tap left to learn - the card IS the second press - so its "ctrl+c
        // again to exit" would name a key that closes the card. rano drops it for `QuitCard`.
        let editor = match self.editor.hint_text(self.now_ms) {
            Some(s) => Line::styled(s, Role::Info),
            None => Line::default(),
        };
        let p = self.cfg.palette();
        // The surface in front is `drawn()`'s answer, the value `main_area` draws and `App::key`
        // routes on, so the bar cannot describe a pane open behind another. The order below is the
        // order `App::key` asks in: a card owning every key, the popup, rano, the chrome, the surface.
        let drawn = self.drawn();
        // The cards that own the keyboard come first, in `App::key`'s order: every key is theirs,
        // so the composer's half is dropped - except under the todo card, whose fields ARE the
        // composer. A bar naming a chord the card swallows is a lie that cancels the card.
        if let Some((tail, composer)) = self.card_hint() {
            let head = composer.then_some(&editor);
            return crate::ui::render::row(&centred(head, &tail, w), p);
        }
        // Then the order `App::key` asks in and the slot draws in: the diff popup, the editor pane
        // while it has the keyboard (rano takes every key before `App::key` sees one), an open
        // decision, the quit card, the setting card. Draw order and ask order must not diverge.
        let rano_mode = if drawn == Drawn::DiffPopup && !self.open.is_empty() {
            // A decision under the diff popup has the card's keys (`App::key_diff_popup` yields
            // them), and the popup's own keys lead. The spelling matches the popup edge's, and it
            // says "the popup" because a notice has no diff.
            let own = "the popup: pgup/pgdn scroll · esc closes it";
            return crate::ui::render::row(
                &centred(
                    Some(&Line::styled(own, Role::Faint)),
                    &self.deciding_tail(),
                    w,
                ),
                p,
            );
        } else if drawn == Drawn::DiffPopup {
            // A notice has no file behind it, and neither has the summary turn's own text, so
            // neither bar offers the editor.
            let notice = self.diff_popup.as_ref().is_some_and(|d| {
                matches!(
                    d.body,
                    crate::app::diff_popup::PopupBody::Notice { .. }
                        | crate::app::diff_popup::PopupBody::Summary
                )
            });
            let mute = self.popup_red_repo().map(|r| format!("m mutes {r} · "));
            let notice_bar = format!(
                "{}↑↓ pgup/pgdn scroll · esc closes it",
                mute.unwrap_or_default()
            );
            return crate::ui::render::row(
                &centred(
                    Some(&editor),
                    if notice {
                        notice_bar.as_str()
                    } else {
                        "↑↓ pgup/pgdn scroll · ctrl-] opens it in the editor · esc closes it"
                    },
                    w,
                ),
                p,
            );
        } else if self.editor_focused() {
            // From the table both programs bind, not rano's hand-written sentence, which drifts.
            // The composer's half stays for "esc again to interrupt". The shared keys come first,
            // so a narrow row drops the pane's own keys before the four both promise.
            let shared = crate::app::shared_keys::pane_tail();
            let own = self.editor_key_words();
            let tail = match own.is_empty() {
                true => shared,
                false => format!("{shared} · {own}"),
            };
            return crate::ui::render::row(
                &HintBar {
                    editor,
                    mode: HintMode::Editor,
                }
                .line_with_tail(&tail, w),
                p,
            );
        } else if !self.open.is_empty() {
            // The decision's own bar - a question's names the way to step away, and
            // a permission's says a row number marks rather than answers.
            return crate::ui::render::row(&centred(Some(&editor), &self.deciding_tail(), w), p);
        } else if self.quit_card {
            Some(HintMode::QuitCard)
        } else if self.detached() {
            Some(HintMode::Detached)
        } else if self.editor_drawn() {
            // The composer's keys with the pane still on the screen: the composer's own key first,
            // since the bar keeps its head, and then the same table.
            let tail = format!(
                "enter sends · {PANE_KEYS} · {}",
                crate::app::shared_keys::bar_tail()
            );
            return crate::ui::render::row(
                &HintBar {
                    editor,
                    mode: HintMode::EditorBehind,
                }
                .line_with_tail(&tail, w),
                p,
            );
        } else if self.pick.is_some() {
            // The card's bar is this head's, not rano's `HintMode::Pick`, whose line promises a
            // key that only moves a mark - see `SETTING_BAR`. The model card's line filters, so
            // its digits narrow the list rather than marking a row, and it says so.
            let bar = match self.pick {
                Some(Pick::Model) => MODEL_BAR,
                _ => SETTING_BAR,
            };
            return crate::ui::render::row(&centred(Some(&editor), bar, w), p);
        } else {
            None
        };
        if let Some(mode) = rano_mode {
            return crate::ui::render::row(&HintBar { editor, mode }.line(w), p);
        }
        let tail = match self.focused_surface() {
            Some(s) => self.surface_hint(s),
            // The ctrl-v window: the arrows and the page keys page it and Esc
            // closes it (`key_payload_window`); the composer stays live under it.
            // An open run is the conversation's rows, scrolled as they are; Esc folds it.
            None if self.run_is_open() => "esc folds the run back · click or /t unfolds its rows".to_string(),
            None if self.payload_sel.is_some() => {
                "↑↓ pgup/pgdn or the wheel page the result · a click reads from there · esc closes · enter still sends"
                    .to_string()
            }
            None => self.conversation_hint(),
        };
        // The plugin pane's two dynamic halves come FIRST: the legend's words for the row the
        // pointer is over, and the selected stop's own action letters. Both before the key hints,
        // which fall off a narrow bar's right - a reader pointing at a word wants the word explained.
        let mut lead: Vec<String> = Vec::new();
        // The pane in its column beside the conversation: the bar is the conversation's.
        if self.editor_up() && !self.editor_focused() {
            lead.push(PANE_KEYS.to_string());
        }
        if self.drawn() == Drawn::Surface(Surface::PluginPane) {
            lead.extend(self.plugin_hover_legend().map(str::to_string));
            lead.extend(self.plugin_actions_hint());
        }
        let tail = if lead.is_empty() {
            tail
        } else {
            format!("{} · {tail}", lead.join(" · "))
        };
        let tail = if self.sidebar.drawn {
            format!("alt-< alt-> sidebar width · {tail}")
        } else {
            tail
        };
        crate::ui::render::row(
            &HintBar {
                editor,
                mode: HintMode::Conversation,
            }
            .line_with_tail(&tail, w),
            p,
        )
    }
}
