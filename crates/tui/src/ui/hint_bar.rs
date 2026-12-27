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
    // And the run of notices behind their one line: opened or folded again.
    Chord::Own(Key::AltU),
    Chord::Surface(Surface::Jobs, "jobs"),
    Chord::Own(Key::CtrlP),
    // The box's one list of what waits on the operator, ranked last before the index: the bar
    // drops from the right and the index has to stay on it (R29's remedy rule), so the inbox is
    // the chord a narrow bar gives up first. It is on the bar whole from 244 columns, and the
    // 80-, 120- and 200-column pictures (`tests/data/hint-fit.txt`) are what they were.
    Chord::Surface(Surface::Inbox, "inbox"),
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

    /// The open decision's half of the bar - this head's, not rano's `Deciding` tail: which field
    /// has the keys (the card says it in its own hint row, one spelling), and, while the composer
    /// has them, the way to put the card away - which is the composer's Esc, not the card's.
    pub(crate) fn deciding_tail(&self) -> String {
        let put_away = crate::ui::cards::decision::put_away_hint();
        match self.open.first() {
            Some(d) => {
                let hint = self.ladder_hint(d).trim().to_string();
                if self.card_focus {
                    hint
                } else {
                    format!("{hint} · {put_away}")
                }
            }
            None => put_away.to_string(),
        }
    }

    /// The bar of a card that owns the keyboard: just its tail. Every card here claims Esc and
    /// Ctrl+C itself, so the composer's double-tap half is not drawn over it. Which card is up is
    /// [`App::card_up`]'s answer, so this bar, `App::key` and `App::focused_surface` read one list.
    pub(crate) fn card_hint(&self) -> Option<String> {
        use crate::app::Card;
        let put_away = crate::ui::cards::decision::put_away_hint();
        let tail = match self.card_up()? {
            Card::ModeConfirm => {
                "y confirms · n refuses · esc puts it away (ctrl-c too)".to_string()
            }
            Card::Secret => {
                "type the password · enter gives it · esc refuses (ctrl-c too)".to_string()
            }
            Card::TermAsk => "y ends it · any other key keeps it running".to_string(),
            Card::LinkAsk => "y links · n declines · esc puts it away".to_string(),
            Card::Prompt => {
                format!("type the line · enter sends it · {put_away} · ctrl-c too")
            }
            Card::KeyAsk => {
                format!("{} · ctrl-c too", crate::i18n::t("setup.hint.key_ask"))
            }
            Card::TodoDraft => {
                "tab next field · enter adds it · esc cancels (ctrl-c too)".to_string()
            }
        };
        Some(tail)
    }

    /// The composer's half of the bar, naming only a double-tap the next key really keeps: a
    /// card, popup or surface in front claims Esc or Ctrl+C before the editor does, and a hint
    /// promising an exit or an interrupt that press does not do is worse than none.
    fn editor_hint(&self, esc_lands: bool, ctrl_c_lands: bool) -> Line {
        if esc_lands && self.editor.interrupt_armed(self.now_ms) {
            return Line::styled(letibot_ui::editor::ESC_HINT, Role::Info);
        }
        if ctrl_c_lands && self.editor.quit_armed(self.now_ms) {
            return Line::styled(letibot_ui::editor::QUIT_HINT, Role::Info);
        }
        Line::default()
    }

    /// Which of the composer's double-taps reach it in the conversation's own state, as
    /// `(esc, ctrl_c)`: a surface, find bar, popup or room switcher claims the key first, and an
    /// Esc that closes something else (a selection, a child page, the scrollback, a run) is not
    /// the pair's first press.
    fn double_taps_land(&self) -> (bool, bool) {
        if self.focused_surface().is_some()
            || self.find.is_some()
            || self.diff_popup.is_some()
            || self.nav.switcher.is_some()
        {
            return (false, false);
        }
        let esc = !self.sidebar.focus
            && self.selection.is_none()
            && self.child_page.is_none()
            && self.following()
            && self.parent_session().is_none()
            && self.dead_view.is_none()
            && self.operator_run.is_none()
            && !self.payload_window_open()
            && !self.run_is_open();
        (esc, true)
    }

    /// The bottom bar: what the keys do, right now. The composer owns the first half and changes it
    /// after the first Esc or Ctrl+C, which is how anyone finds out a double-tap exists; the head
    /// owns the second half, which is its own keys.
    pub(crate) fn hint_bar(&self, w: usize) -> String {
        let p = self.cfg.palette();
        // The surface in front is `drawn()`'s answer, the value `main_area` draws and `App::key`
        // routes on, so the bar cannot describe a pane open behind another. The order below is the
        // order `App::key` asks in: a card owning every key, the popup, rano, the chrome, the surface.
        let drawn = self.drawn();
        // The cards that own the keyboard come first, in `App::key`'s order: every key is theirs,
        // so the composer's half is dropped. A bar naming a chord the card swallows is a lie that
        // cancels the card.
        if let Some(tail) = self.card_hint() {
            return crate::ui::render::row(&centred(None, &tail, w), p);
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
                    None,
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
            // The shared keys come first, so a narrow row drops the pane's own keys before the
            // four both promise. The pane has the keys, so no double-tap is the composer's.
            let shared = crate::app::shared_keys::pane_tail();
            let own = self.editor_key_words();
            let tail = match own.is_empty() {
                true => shared,
                false => format!("{shared} · {own}"),
            };
            return crate::ui::render::row(
                &HintBar {
                    editor: self.editor_hint(false, false),
                    mode: HintMode::Editor,
                }
                .line_with_tail(&tail, w),
                p,
            );
        } else if self.quit_card {
            // Ahead of a decision, because the head's card is drawn ahead of one and owns the keys
            // while it is up: the bar names the card's own `1/2` and `esc stays`.
            Some(HintMode::QuitCard)
        } else if !self.open.is_empty() {
            // The decision's own bar - which field has the keys, and, with the composer's, the way
            // to step away. The decision claims Esc - back to the prompt from the card, the card
            // away from the composer - never Ctrl+C: the second Ctrl+C opens the head's own card
            // over it.
            let editor = self.editor_hint(false, true);
            return crate::ui::render::row(&centred(Some(&editor), &self.deciding_tail(), w), p);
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
                    editor: self.editor_hint(true, true),
                    mode: HintMode::EditorBehind,
                }
                .line_with_tail(&tail, w),
                p,
            );
        } else if self.pick.is_some() {
            // The card's bar is this head's, not rano's `HintMode::Pick`, whose line promises a
            // key that only moves a mark - see `SETTING_BAR`. The model card's line filters, so
            // its digits narrow the list rather than marking a row, and it says so. The card
            // claims Esc and Ctrl+C, so the composer's double-tap half is not drawn over it.
            let bar = match self.pick {
                Some(Pick::Model) => MODEL_BAR,
                _ => SETTING_BAR,
            };
            return crate::ui::render::row(&centred(None, bar, w), p);
        } else {
            None
        };
        if let Some(mode) = rano_mode {
            let editor = match mode {
                HintMode::QuitCard => Line::default(),
                _ => self.editor_hint(true, true),
            };
            return crate::ui::render::row(&HintBar { editor, mode }.line(w), p);
        }
        let conversation =
            self.focused_surface().is_none() && !self.run_is_open() && self.payload_sel.is_none();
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
        let (esc_lands, ctrl_c_lands) = self.double_taps_land();
        let editor = self.editor_hint(esc_lands, ctrl_c_lands);
        let room = match editor.width() {
            0 => w,
            n => w.saturating_sub(n + 3),
        };
        let tail = fit_items(&tail, room, conversation.then_some(MORE_KEYS));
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

/// What ends a conversation bar that had to drop keys: the help lists every one.
pub(crate) const MORE_KEYS: &str = "f1 all keys";

/// A pane's own `?` item, which lists every key the pane takes.
const PANE_MORE: &str = "? keys";

/// `tail` cut to `room` columns by whole ` · ` items from the right, never inside one. With `more`,
/// a bar that lost items ends with it in place of the last of them.
pub(crate) fn fit_items(tail: &str, room: usize, more: Option<&str>) -> String {
    use crate::ui::render::visible_width;
    if visible_width(tail) <= room {
        return tail.to_string();
    }
    // A pane that binds `?` to its key card keeps that item last, as the way to the rest.
    if tail.split(" · ").any(|i| i == PANE_MORE) {
        let rest: Vec<&str> = tail.split(" · ").filter(|i| *i != PANE_MORE).collect();
        return fit_with(&rest.join(" · "), room, Some(more.unwrap_or(PANE_MORE)));
    }
    fit_with(tail, room, more)
}

/// The longest run of whole items of `tail` that leaves room for `more`, then `more`. This runs
/// every frame, so it walks the item boundaries instead of building candidates.
fn fit_with(tail: &str, room: usize, more: Option<&str>) -> String {
    use crate::ui::render::visible_width;
    let more_cols = more.map_or(0, |m| visible_width(m) + 3);
    let end = tail
        .match_indices(" · ")
        .map(|(i, _)| i)
        .chain(std::iter::once(tail.len()))
        .take_while(|&i| visible_width(&tail[..i]) + more_cols <= room)
        .last();
    match (end, more) {
        (Some(i), Some(m)) => format!("{} · {m}", &tail[..i]),
        (Some(i), None) => tail[..i].to_string(),
        (None, Some(m)) if visible_width(m) <= room => m.to_string(),
        _ => crate::ui::render::trim_to(tail.split(" · ").next().unwrap_or(tail), room),
    }
}
