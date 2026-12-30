//! The permission card: a call waiting on the person, its ladder of options, and what the card says
//! about how it was decided once it has been - drawn by `rano::agent::decision` from the open
//! decision this head holds.

use crate::app::*;
use crate::ui::render::{row, text_rows};
use crate::ui::*;
use letibot_sessionlog::view::OpenDecision;
#[cfg(test)]
use letibot_sessionlog::view::SettledDecision;
use letibot_ui::painter::Sgr;
use rano::agent::decision as card;
use rano::width::text as width;

/// How a question card says Esc and alt-a - on the card's last row and on the hint bar under it,
/// one spelling for both. Esc puts the card away and answers nothing; alt-a brings it back. The
/// words are the catalog's, so a card and the bar under it cannot be drawn in two languages.
pub(crate) fn put_away_hint() -> &'static str {
    crate::i18n::t("card.put_away")
}

/// How the card says the composer has the keys: on the card and on the bar under it, one spelling.
/// A line typed under a card is a prompt, and this is how the card is reached for an answer.
pub(crate) fn draft_hint() -> &'static str {
    crate::i18n::t("card.focus.prompt")
}

/// How a ladder says its keys: a row number or the arrows marks a row, Enter answers it - on the
/// card and on the bar, one spelling. Digits and arrows are the only selectors: nothing typed in the
/// composer picks a rung, and the rung's own words are typed in the card's box.
pub(crate) fn ladder_hint() -> &'static str {
    crate::i18n::t("card.ladder_hint")
}

/// A question's ladder: its digits are the characters of its reply, so only the arrows mark a row, and
/// the reply is typed in the box under the rows. Its rows carry no number, since a drawn number is
/// the promise that the digit marks the row.
pub(crate) fn question_ladder_hint() -> &'static str {
    crate::i18n::t("card.question_ladder_hint")
}

/// A question with nothing to choose from: its reply box is the answer, and Enter in it the key.
pub(crate) fn no_ladder_hint() -> &'static str {
    crate::i18n::t("card.no_ladder_hint")
}

/// The seat a board question was relayed from: `relay-ask:<seat>:<hash>` and `seat-ask:<seat>:<hash>`
/// are the daemon's ids for a question another session's todo row asks, relayed to the operator's
/// head because nobody watches that board. `None` for this session's own cards and a child's.
pub(crate) fn board_asker(d: &OpenDecision) -> Option<&str> {
    if !is_board_ask(&d.req_id) {
        return None;
    }
    let from_id = d
        .req_id
        .strip_prefix("relay-ask:")
        .or_else(|| d.req_id.strip_prefix("seat-ask:"))
        .map(|rest| rest.rsplit_once(':').map_or(rest, |(seat, _)| seat));
    d.subagent
        .as_ref()
        .map(|s| s.handle.as_str())
        .filter(|h| !h.is_empty())
        .or(from_id)
}

/// A question another seat's board asks, relayed here: it never takes the keyboard. It waits on
/// the seat-questions line until the operator opens it.
pub(crate) fn is_board_ask(req_id: &str) -> bool {
    req_id.starts_with("relay-ask:") || req_id.starts_with("seat-ask:")
}

/// How long the seat-questions line is drawn loud after a new board question.
pub(crate) const BOARD_FLASH_MS: u64 = 3_000;

/// What a rung does with the words in the card's reply box, typed beside the mark.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Words {
    /// The rung writes a rule, and the words are the glob it is written with.
    Glob,
    /// The rung refuses, and the words are what the model is told.
    Reason,
    /// The rung answers on its own; words typed here have nowhere to go.
    None,
}

/// How long a permission card ignores the key that answers it, `MODE_ARM_MS`'s window one card over:
/// a typed line means something to the marked rung, so an Enter meant for the composer would deny
/// with the operator's words as reason. Digits and arrows only mark, so they are not held.
pub(crate) const DEC_ARM_MS: u64 = 500;

/// What a card that has just appeared says when it refuses the key that would answer it.
pub(crate) fn arming_said() -> &'static str {
    crate::i18n::t("card.arm_waiting")
}

/// How many diff rows a permission card draws before it folds the rest: a small edit fits whole,
/// and a big one cannot push the ladder off the screen.
pub(crate) const CARD_DIFF_ROWS: usize = 12;

/// The key that opens the card's diff whole, and folds it again.
pub(crate) const CARD_DIFF_KEY: &str = "alt-d";

/// What the card's words become for a rung of the marked kind, or the sentence that says it has
/// nowhere to go here. One reading for Enter on a row and Enter in the reply box, so the two
/// cannot disagree about what the words mean.
pub(crate) fn marked_words(
    kind: letibot_sessionlog::event::OptionKind,
    label: &str,
    typed: &str,
) -> Result<MarkedWords, String> {
    let words = typed.trim();
    match words_for_kind(kind) {
        Words::None if !words.is_empty() => {
            Err(crate::i18n::tf("card.words.refused", &[("label", label)]))
        }
        _ if words.is_empty() => Ok(MarkedWords::Bare),
        Words::Glob => Ok(MarkedWords::Glob(words.to_string())),
        Words::Reason => Ok(MarkedWords::Reason(words.to_string())),
        Words::None => Ok(MarkedWords::Bare),
    }
}

/// A typed line spent on the marked rung: the two fields an `Action::Answer` carries besides the id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum MarkedWords {
    /// Nothing typed, so nothing to carry.
    Bare,
    /// An always-allow's glob.
    Glob(String),
    /// A refusal's reason, which the model is told.
    Reason(String),
}

impl MarkedWords {
    /// The `(pattern, note)` pair, in the order `Action::Answer` takes them.
    pub(crate) fn into_answer(self) -> (Option<String>, Option<String>) {
        match self {
            MarkedWords::Bare => (None, None),
            MarkedWords::Glob(p) => (Some(p), None),
            MarkedWords::Reason(why) => (None, Some(why)),
        }
    }
}

/// What the marked rung does with a typed line. The kind is the daemon's own, so the card and the
/// gate cannot disagree about which rung takes a reason and which takes a rule.
pub(crate) fn words_for(d: &OpenDecision, at: usize) -> Words {
    d.options
        .get(at)
        .map_or(Words::None, |o| words_for_kind(o.kind))
}

fn words_for_kind(kind: letibot_sessionlog::event::OptionKind) -> Words {
    use letibot_sessionlog::event::OptionKind as K;
    match kind {
        K::AllowAlways => Words::Glob,
        K::RejectOnce | K::RejectAlways => Words::Reason,
        _ => Words::None,
    }
}

/// What a permission card says about its two standing rungs, in the content half: what a session
/// grant lasts and where a durable rule is written, not inside the Deny button. The mode is named
/// when this head knows it, since the rungs narrow the mode's.
fn grant_sentence(d: &OpenDecision, mode: &str) -> Option<String> {
    use letibot_sessionlog::event::OptionKind as K;
    let mut said: Vec<&str> = Vec::new();
    // A relayed ask's grant is the asking session's gate's, and this head's mode is not its mode.
    let relayed = relayed_role(d).is_some();
    if d.options.iter().any(|o| o.kind == K::AllowSession) {
        said.push(match relayed {
            true => crate::i18n::t("card.grant.session_relayed"),
            false => crate::i18n::t("card.grant.session"),
        });
    }
    if d.options.iter().any(|o| o.kind == K::AllowAlways) {
        said.push(crate::i18n::t("card.grant.durable"));
    }
    let mode = match mode.trim() {
        _ if relayed => String::new(),
        "" => String::new(),
        m => crate::i18n::tf("card.grant.mode", &[("mode", m)]),
    };
    (!said.is_empty()).then(|| format!("{mode}{}", said.join(" · ")))
}

/// Who asks, by role and work, when the card is relayed from a review queue.
pub(crate) fn relayed_role(d: &OpenDecision) -> Option<&str> {
    d.subagent
        .as_ref()
        .map(|s| s.role.as_str())
        .filter(|r| !r.is_empty())
}

/// Layer A's line when it read nothing about the action: `ask — intents [unknown] over []`. It
/// says no more than the headline, so the card leaves it off.
pub(crate) fn reading_is_empty(detail: &str) -> bool {
    let Some((_, rest)) = detail.split_once(" — intents [") else {
        return false;
    };
    let Some((intents, rest)) = rest.split_once(']') else {
        return false;
    };
    let rest = rest.strip_prefix(" over []").unwrap_or(rest);
    rest.trim().is_empty() && intents.split_whitespace().all(|i| i == "unknown")
}

/// A rung's label in the language this head draws in. In English the daemon's label is drawn
/// unchanged. A translation takes the words from the catalog by the rung's stable id, except where
/// two rungs share an id and for the two that carry a VALUE (an always-allow's rule, a grant's
/// program), whose value is the daemon's data and is taken out of its sentence.
fn option_label(o: &letibot_sessionlog::event::DecisionOption) -> String {
    use letibot_sessionlog::event::OptionKind as K;
    if crate::i18n::active() == crate::i18n::Lang::En {
        return o.label.clone();
    }
    const MEMORY_DENY: &str = "No — it does not start";
    if o.label.trim() == MEMORY_DENY {
        return crate::i18n::t("card.option.memory_deny").to_string();
    }
    match o.option_id.as_str() {
        "allow_once" => crate::i18n::t("card.option.allow_once").to_string(),
        "deny" => crate::i18n::t("card.option.deny").to_string(),
        "deny_and_tell" => crate::i18n::t("card.option.deny_and_tell").to_string(),
        "grant_memory" => crate::i18n::t("card.option.grant_memory").to_string(),
        "grant_memory_session" => crate::i18n::t("card.option.grant_memory_session").to_string(),
        _ => match (o.kind, backticked(&o.label)) {
            (K::AllowAlways, Some(rule)) => {
                crate::i18n::tf("card.option.allow_always", &[("rule", &rule)])
            }
            (K::AllowSession, Some(program)) => crate::i18n::tf(
                "card.option.allow_program_session",
                &[("program", &program)],
            ),
            (K::AllowSession, None) => {
                crate::i18n::t("card.option.allow_class_session").to_string()
            }
            _ => o.label.clone(),
        },
    }
}

/// The first `…` span of a label - the rule or the program the daemon put in it.
fn backticked(label: &str) -> Option<String> {
    let open = label.find('`')? + 1;
    let close = label[open..].find('`')? + open;
    (!label[open..close].trim().is_empty()).then(|| label[open..close].to_string())
}

/// rano's sentence for a card no oracle saw, in rano's own words: it is DRAWN by rano's card, and
/// this head only counts its rows and finds where it landed, so translating it here would look for
/// a sentence that is not on the screen.
const NO_ORACLE: &str = "  no oracle was consulted for this one — the judgement is yours alone";

/// A ladder row with its number: the digit that marks it is drawn on it, `1`-`9`; a row past the
/// ninth has no digit and is padded to line up.
pub(crate) fn numbered(i: usize, body: &str) -> String {
    let body = row_body(body);
    if i < 9 {
        format!("{}  {body}", i + 1)
    } else {
        format!("   {body}")
    }
}

/// A row's body alone, for a card whose rows carry no number: an empty choice reads as one rather
/// than as a blank highlighted row.
fn row_body(body: &str) -> String {
    if body.trim().is_empty() {
        crate::i18n::t("card.empty_answer").to_string()
    } else {
        body.to_string()
    }
}

/// What a card says over an excerpt that is not a change to the file: the tool's own reason first,
/// then what allowing the call actually does. A proposal is drawn under it when the call carried
/// one, and the sentence has to change with it - "the lines below" over nothing is a promise the
/// card would not keep.
pub(crate) fn card_refusal_line(note: &str, has_proposal: bool) -> String {
    match has_proposal {
        true => {
            format!("  {note} — nothing would be written; below is what this call asked to write")
        }
        false => format!("  {note} — so this call would write nothing"),
    }
}

/// rano draws the ask as ONE row cut at the card's width, so a long question loses its tail while
/// the ladder still offers every item. The same words go back wrapped, and the rows they take are
/// where what belongs under the question goes. While the card has the keys the question is drawn in
/// the attention register: the header is how a reader sees which of the two fields on the screen
/// an Enter answers.
fn wrap_the_ask(
    content: &mut Vec<rano::render::Line>,
    d: &OpenDecision,
    w: usize,
    role: rano::style::Role,
) -> usize {
    if content.is_empty() {
        return 0;
    }
    let headline = rano::agent::decision::ask_without_target(&d.summary, &d.target)
        .unwrap_or_else(|| d.summary.clone());
    let asked = rano::agent::text::clean_line(&format!("? {headline} [{}]", d.kind));
    let rows = rano::agent::text::wrapped(&asked, w, role);
    let rows_taken = rows.len();
    content.splice(0..1, rows);
    rows_taken
}

impl App {
    /// The diff the call would apply, drawn by the tool row's renderer and folded at
    /// [`CARD_DIFF_ROWS`] with a count, unless alt-d opened it on this card.
    ///
    /// An excerpt that is not a change to the file says so first, in the tool's own words: an `edit`
    /// whose text is not there would write nothing, and a card that drew its proposal as though it
    /// were the change would be asking about a file that is not on disk.
    pub(crate) fn card_diff_rows(&self, d: &OpenDecision, w: usize) -> Vec<String> {
        let p = self.cfg.palette();
        let open = self.dec_diff_open == d.req_id;
        let mut out = Vec::new();
        for e in &d.edits {
            if !e.note.is_empty() {
                let why = card_refusal_line(&e.note, !e.after.trim().is_empty());
                for l in rano::agent::text::wrap(&why, w) {
                    out.push(row(&rano::agent::pane::faint(&l), p));
                }
            }
            let (diff, folded) = if open {
                // Open: the card is laid out whole, so nothing is cut and there is no seam to say
                // what was. It is the one surface with no pane to be short of.
                (
                    edit_diff_rows(
                        e,
                        w.saturating_sub(2),
                        &self.cfg,
                        self.diff_split,
                        usize::MAX,
                    ),
                    None,
                )
            } else {
                edit_diff_folded(
                    e,
                    w.saturating_sub(2),
                    &self.cfg,
                    self.diff_split,
                    &d.target,
                    CARD_DIFF_ROWS,
                )
            };
            let rows = diff.rows_under(&d.target);
            let keep = if open {
                rows.len()
            } else {
                CARD_DIFF_ROWS.min(rows.len())
            };
            out.extend(
                text_rows(&rows[..keep], p)
                    .into_iter()
                    .map(|l| format!("  {l}")),
            );
            // The fold's own words when the head chose the rows: what is under the cut is the
            // change and the context, and a person reads which before they reach for the key.
            if let Some(h) = folded {
                out.push(row(&h.seam_row(2, w, CARD_DIFF_KEY), p));
                continue;
            }
            let said = match rows.len() - keep {
                0 if open && rows.len() > CARD_DIFF_ROWS => {
                    format!(
                        "  {}",
                        crate::i18n::tf("card.diff.folded", &[("key", CARD_DIFF_KEY)])
                    )
                }
                // The rows could not be measured to their source lines: `+N diff rows` is the
                // only count that is honest about a cut whose shape is unknown.
                0 => continue,
                hidden => format!(
                    "  {}",
                    crate::i18n::tf(
                        "card.diff.more",
                        &[("n", &hidden.to_string()), ("key", CARD_DIFF_KEY)],
                    )
                ),
            };
            out.push(row(
                &rano::agent::pane::faint(rano::agent::text::trim_to(&said, w)),
                p,
            ));
        }
        out
    }

    /// alt-d: the front card's diff whole, or folded again.
    pub(crate) fn toggle_card_diff(&mut self) {
        let Some(d) = self.open.first().filter(|d| !d.edits.is_empty()) else {
            self.say(crate::i18n::t("card.no_card"));
            return;
        };
        if self.dec_diff_open == d.req_id {
            self.dec_diff_open.clear();
        } else {
            self.dec_diff_open = d.req_id.clone();
        }
    }

    /// The rungs, in this head's words: rano puts each option's id beside a label that already says
    /// the answer, and a head that printed both would promise a key nobody has. The ranges come out
    /// of the same walk as the rows, so a click and the drawing cannot disagree.
    pub(crate) fn ladder_rows(
        &self,
        d: &OpenDecision,
        w: usize,
    ) -> (Vec<rano::render::Line>, Vec<std::ops::Range<usize>>) {
        let mut rows = Vec::new();
        let mut spans = Vec::new();
        let sel = self.sel.min(d.options.len().saturating_sub(1));
        for (i, o) in d.options.iter().enumerate() {
            let first = rows.len();
            let picked = i == sel;
            let marker = if picked { "▸" } else { " " };
            for l in super::wrap_hung(&format!("  {marker} {}", numbered(i, &option_label(o))), w) {
                rows.push(if picked {
                    rano::agent::text::styled(l, rano::render::Style::new().reverse())
                } else {
                    rano::agent::text::one(l, rano::style::Role::Pending)
                });
            }
            spans.push(first..rows.len());
        }
        (rows, spans)
    }

    /// A question's ladder: the model's choices as prose, unnumbered because a question's digits are
    /// the characters of its reply. The reply in the person's own words is the card's box, drawn
    /// under these rows by [`App::field_rows`] and reached by `↓` off the last one.
    pub(crate) fn question_rows(
        &self,
        d: &OpenDecision,
        w: usize,
    ) -> (Vec<rano::render::Line>, Vec<std::ops::Range<usize>>) {
        let mut rows = Vec::new();
        let mut spans = Vec::new();
        let n = decision_rows(d);
        let sel = self.sel.min(n.saturating_sub(1));
        for (i, choice) in d.choices.iter().enumerate() {
            let body = row_body(choice);
            let first = rows.len();
            let picked = i == sel;
            let marker = if picked { "▸" } else { " " };
            for l in super::wrap_hung(&format!("  {marker} {body}"), w) {
                rows.push(if picked {
                    rano::agent::text::styled(l, rano::render::Style::new().reverse())
                } else {
                    rano::agent::text::one(l, rano::style::Role::Pending)
                });
            }
            spans.push(first..rows.len());
        }
        (rows, spans)
    }

    /// What the card's reply box is for, by what its marked row does with words: a question takes a
    /// reply; a deny takes the reason the model is told, an always-allow the rule it writes; any
    /// other rung takes nothing, and the box says so rather than promising a spend that never
    /// happens.
    pub(crate) fn field_purpose(&self, d: &OpenDecision) -> Words {
        if d.kind == "question" {
            return Words::Reason;
        }
        words_for(d, self.sel)
    }

    /// The card's own reply box: three rows, a bordered one-line field inside the card, always drawn
    /// on every decision card so the card's height does not move with its mark. Its top edge carries
    /// the box's name (`reply`, `reason`, `rule`, `words`), the row under it the words typed in it or,
    /// empty, what they are for. The frame is lit while the box has the keys and faint otherwise.
    /// Returns the rows and, while the box has the keys, the caret's column in the text row.
    pub(crate) fn field_rows(&self, d: &OpenDecision, w: usize) -> (Vec<String>, Option<usize>) {
        let purpose = self.field_purpose(d);
        let question = d.kind == "question";
        let (label, placeholder) = match (purpose, question) {
            (_, true) => (
                crate::i18n::t("card.field.label.reply"),
                crate::i18n::t("card.field.reply"),
            ),
            (Words::Reason, false) => (
                crate::i18n::t("card.field.label.reason"),
                crate::i18n::t("card.field.reason"),
            ),
            (Words::Glob, false) => (
                crate::i18n::t("card.field.label.rule"),
                crate::i18n::t("card.field.rule"),
            ),
            (Words::None, false) => (
                crate::i18n::t("card.field.label.none"),
                crate::i18n::t("card.field.none"),
            ),
        };
        let lit = self.card_focus && self.card_in_field;
        let frame = if lit {
            rano::style::Role::Info
        } else {
            rano::style::Role::Faint
        };
        let p = self.cfg.palette();
        let nothing = rano::render::Line::default();
        let mut top = rano::agent::composer::box_edge(
            w,
            '╭',
            '╮',
            &rano::agent::text::one(label, rano::style::Role::Plain),
            &nothing,
        );
        top.style = rano::render::Style::of(frame);
        let mut bottom = rano::agent::composer::box_edge(w, '╰', '╯', &nothing, &nothing);
        bottom.style = rano::render::Style::of(frame);
        // The text row, the composer box's own shape one register over: the words as typed, or the
        // placeholder in the faint register. `inner` is what the editor is given, as in
        // `composer_rows`, so the two walls line up with the composer's under the card.
        let inner = w.saturating_sub(4).max(4);
        let (body, caret) = if self.card_field.text().is_empty() {
            let said = rano::agent::text::trim_to(placeholder, inner.saturating_sub(2));
            (
                row(&rano::agent::pane::faint(format!("› {said}")), p),
                Some(4),
            )
        } else {
            let (lines, (crow, ccol)) = self.card_field.render(inner, p);
            // One line: the row the caret is on, the way the composer scrolls to its own.
            (lines.get(crow).cloned().unwrap_or_default(), Some(ccol + 2))
        };
        let wall = p.painted(frame, "│");
        let text = format!("{wall} {}{wall}", width::fit(&body, inner + 1));
        (
            vec![row(&top, p), text, row(&bottom, p)],
            lit.then_some(caret.unwrap_or(2)),
        )
    }

    /// The reply box's first row (its top edge) in the card's pinned half: after the rows and the
    /// deadline line, before the hints. Where a click on it and the caret are measured from.
    pub(crate) fn field_at(&self, d: &OpenDecision, w: usize) -> usize {
        let rungs = if d.kind == "question" {
            self.question_rows(d, w).0.len()
        } else {
            self.ladder_rows(d, w).0.len()
        };
        rungs + self.deadline_rows(d, w).len()
    }

    /// Where the answer half's rungs were drawn, for the click record: this head's own rows for
    /// both kinds - a question's choices, a permission's ladder. The reply box's rows are recorded
    /// beside them by the screen, as one more stop.
    pub(crate) fn choice_rows(&self, d: &OpenDecision, w: usize) -> Vec<std::ops::Range<usize>> {
        if d.kind == "question" {
            self.question_rows(d, w).1
        } else {
            self.ladder_rows(d, w).1
        }
    }

    /// Whether the front card is still in its first moments, so the Enter on its way belongs to the
    /// composer rather than to the card. A permission's only, and only where this head has a clock:
    /// `now_ms` zero is a test or a replay, and a window nobody can measure is not a window.
    pub(crate) fn card_arming(&self) -> bool {
        self.open.first().is_some_and(|d| d.kind != "question")
            && self.now_ms > 0
            && self.now_ms.saturating_sub(self.card_arrived) < DEC_ARM_MS
    }

    /// How long there is and what silence does: the one line of rano's answer half this head keeps,
    /// because it is a fact about the ask rather than a description of a card.
    fn deadline_rows(&self, d: &OpenDecision, w: usize) -> Vec<rano::render::Line> {
        let Some(deadline) = d.deadline else {
            return Vec::new();
        };
        let left = match deadline.checked_sub(self.now_ms) {
            Some(left) => rano::agent::text::countdown(left),
            // Past its deadline: the daemon settled it without telling this head, and a count into
            // negative seconds reads as a rendering fault.
            None => crate::i18n::tf(
                "card.deadline_past",
                &[("s", &((self.now_ms - deadline) / 1000).to_string())],
            ),
        };
        let clause = match d.on_timeout {
            letibot_sessionlog::event::OnTimeout::Deny => crate::i18n::t("card.timeout.deny"),
            letibot_sessionlog::event::OnTimeout::Allow => crate::i18n::t("card.timeout.allow"),
            letibot_sessionlog::event::OnTimeout::Ask => crate::i18n::t("card.timeout.ask"),
        };
        super::wrap_hung(&format!("  {left} · {clause}"), w)
            .into_iter()
            .map(|l| rano::agent::text::one(l, rano::style::Role::Faint))
            .collect()
    }

    /// What the marked rung will do with the words in the card's reply box, or with the silence: the
    /// rule that will be written, the sentence the model will be handed, or that this rung has no
    /// use for them. Nothing when the box is empty, and nothing while the card has no keys.
    fn words_preview(&self, d: &OpenDecision, w: usize) -> Option<rano::render::Line> {
        if !self.card_focus {
            return None;
        }
        let words = self.card_field.text().trim();
        if words.is_empty() {
            return None;
        }
        let at = self.sel.min(d.options.len().saturating_sub(1));
        let said = match words_for(d, at) {
            Words::Glob => format!(
                "  {}",
                crate::i18n::tf("card.words.glob", &[("rule", words)])
            ),
            Words::Reason => {
                format!(
                    "  {}",
                    crate::i18n::tf("card.words.reason", &[("words", words)])
                )
            }
            Words::None => format!("  {}", crate::i18n::t("card.words.none")),
        };
        Some(rano::agent::text::one(
            rano::agent::text::trim_to(&said, w),
            rano::style::Role::Pending,
        ))
    }

    /// The card's title for the bar: the ask without its target, cut to a length the bar can carry
    /// beside the keys.
    fn card_title(d: &OpenDecision) -> String {
        const KEEP: usize = 40;
        let title = rano::agent::decision::ask_without_target(&d.summary, &d.target)
            .unwrap_or_else(|| d.summary.clone());
        let title = title.trim();
        let cut: String = title.chars().take(KEEP).collect();
        if title.chars().count() > KEEP {
            format!("{cut}…")
        } else {
            cut
        }
    }

    /// The card's hint line, one spelling with the bar under it, saying which field an Enter answers.
    /// With the composer's keys: `prompt`, and the way up into the card. With a row's: the title being
    /// answered, the ladder's keys, and the way back down. With the reply box's: the title, what the
    /// box takes, and the way back down.
    pub(crate) fn ladder_hint(&self, d: &OpenDecision) -> String {
        let title = Self::card_title(d);
        if !self.card_focus {
            return format!("  {}", draft_hint());
        }
        if self.card_in_field {
            let what = match (self.field_purpose(d), d.kind == "question") {
                (_, true) => crate::i18n::t("card.focus.field.reply"),
                (Words::Glob, false) => crate::i18n::t("card.focus.field.rule"),
                (Words::Reason, false) => crate::i18n::t("card.focus.field.reason"),
                (Words::None, false) => crate::i18n::t("card.focus.field.none"),
            };
            let row = match board_asker(d) {
                Some(_) => "card.focus.field.board",
                None => "card.focus.field",
            };
            return format!(
                "  {}",
                crate::i18n::tf(row, &[("title", &title), ("what", what)])
            );
        }
        let keys = if d.kind == "question" {
            if decision_rows(d) == 0 {
                no_ladder_hint().to_string()
            } else {
                question_ladder_hint().to_string()
            }
        } else {
            let at = self.sel.min(d.options.len().saturating_sub(1));
            match words_for(d, at) {
                Words::Glob => format!("{} · {}", ladder_hint(), crate::i18n::t("card.hint.rule")),
                Words::Reason => {
                    format!("{} · {}", ladder_hint(), crate::i18n::t("card.hint.reason"))
                }
                Words::None => ladder_hint().to_string(),
            }
        };
        let row = match board_asker(d) {
            Some(_) => "card.focus.row.board",
            None => "card.focus.row",
        };
        format!(
            "  {}",
            crate::i18n::tf(row, &[("title", &title), ("keys", &keys)])
        )
    }

    /// The card split in two: `content` is the question and its evidence, a viewport that shrinks
    /// and scrolls; `choices` is the ladder, the reply box and the hints, never trimmed or scrolled,
    /// because they are the answer. The answer half is wholly this head's, so rano's rungs take its
    /// words. The third element says the pane at `h` is too short for the card: its grant sentence
    /// has been dropped.
    pub(crate) fn decision_card(
        &self,
        d: &OpenDecision,
        w: usize,
        h: usize,
    ) -> (Vec<String>, Vec<String>, bool) {
        let view = self.decision_view(d);
        let (mut content, _) = view.split(w);
        // The question in the attention register while the card has the keys: the header is the
        // loudest thing on the card, and which field an Enter answers should be readable from it.
        let mut under = wrap_the_ask(
            &mut content,
            d,
            w,
            if self.card_focus {
                rano::style::Role::Attention
            } else {
                rano::style::Role::Pending
            },
        );
        let p = self.cfg.palette();
        let question = d.kind == "question";
        // A board question another seat asked is headed by whose it is, above the question: a
        // reader must not take a relayed ask for their own session's. The seat is printed
        // as the room's roster prints it - its handle at its box - and never as the raw seat id.
        if let Some(seat) = board_asker(d) {
            // A sibling SESSION of this daemon asks by id (`seat-ask:s-…`): the header names it as
            // ctrl-s does, by its own title, since the id is not what a person calls it (US-47).
            let seat = if self.sessions.iter().any(|s| s.session_id == seat) {
                self.session_label(seat)
            } else {
                self.seat_handle(seat)
            };
            let said = crate::i18n::tf("card.board_question", &[("seat", &seat)]);
            let header = rano::agent::text::wrap(&format!("! {said}"), w);
            let headed = header.len();
            for (i, l) in header.into_iter().enumerate() {
                content.insert(i, rano::agent::text::one(l, rano::style::Role::Warning));
            }
            under += headed;
        }
        // A relayed card names its asker by role, under the question, where rano names a child.
        if let Some(role) = relayed_role(d) {
            let at = under.min(content.len());
            let said = crate::i18n::tf("card.from_role", &[("role", role)]);
            for (i, l) in super::wrap_hung(&format!("    {said}"), w)
                .into_iter()
                .enumerate()
            {
                content.insert(at + i, rano::agent::text::one(l, rano::style::Role::Faint));
            }
        }
        if !question && d.advice.is_none() && !self.oracle_matters(d) {
            let n = rano::agent::text::wrap(NO_ORACLE, w).len();
            if let Some(at) = content
                .iter()
                .position(|l| l.plain().starts_with("  no oracle was consulted"))
            {
                content.drain(at..(at + n).min(content.len()));
            }
        }
        // Both kinds are this head's rows, so a digit, a click and the drawing cannot disagree
        // about what row two is: a question's choices, a permission's ladder.
        let rungs = if question {
            self.question_rows(d, w).0
        } else {
            self.ladder_rows(d, w).0
        };
        // What a grant lasts, where the button cannot say it: the label is one line, and the
        // sentence a person needs to weigh the rungs is read in the half that scrolls.
        let mut grant_at = None;
        // A card Claude Code raised is decided under its own mode, not letibot's.
        let engine_mode = self
            .settings
            .iter()
            .find(|r| r.key == letibot_sessionlog::protocol::ENGINE_MODE_KEY)
            .map(|r| r.value.clone())
            .filter(|_| d.req_id.starts_with("cc-"));
        let mode = engine_mode.unwrap_or_else(|| self.mode_current());
        if let Some(said) = grant_sentence(d, &mode) {
            let first = content.len();
            for l in super::wrap_hung(&format!("  {said}"), w) {
                content.push(rano::agent::text::one(l, rano::style::Role::Faint));
            }
            grant_at = Some(first..content.len());
        }
        // The shadow's verdict on a relayed card: observe-only, so it sits with the facts.
        if let Some(line) = d.shadow.as_deref().filter(|l| !l.trim().is_empty()) {
            content.push(rano::agent::text::one(
                rano::agent::text::trim_to(&format!("  {line}"), w),
                rano::style::Role::Faint,
            ));
        }
        let mut choices = rungs;
        // What silence does, below the ladder because that is the order a person reads.
        if d.deadline.is_some() {
            for l in self.deadline_rows(d, w) {
                choices.push(l);
            }
        }
        // The card's own reply box: the one place its words come from. Under the rows, where
        // `↓` off the last one lands, and above the hints that explain it.
        for l in self.field_rows(d, w).0 {
            choices.push(rano::agent::text::one(l, rano::style::Role::Plain));
        }
        // What the words in the box will do, above the hint: the rule that will be saved, or the
        // sentence the model will be given. It is the answer's own meaning, so it sits in the half
        // that never trims.
        if !question && let Some(l) = self.words_preview(d, w) {
            choices.push(l);
        }
        choices.push(rano::agent::text::one(
            rano::agent::text::trim_to(&self.ladder_hint(d), w),
            rano::style::Role::Pending,
        ));
        // Why a rung a person would look for is not on the ladder: the gate leaves a rung off rather
        // than showing a button whose effect it would decline to honour, and a rung that vanished in
        // silence reads as `maybe I misremembered`. In the `choices` half, which is never trimmed.
        if let Some(note) = Some(d.options_note.as_str()).filter(|n| !n.trim().is_empty()) {
            choices.push(rano::agent::pane::faint(rano::agent::text::trim_to(
                &format!("  {note}"),
                w,
            )));
        }
        // What waits behind this card: only the front card is drawn, so a model's question with a
        // deadline behind a todo card could time out unseen.
        let behind = self.open.iter().skip(1).count();
        if behind > 0 && self.open.first().is_some_and(|f| f.req_id == d.req_id) {
            let clock = if self.open.iter().skip(1).any(|o| o.deadline.is_some()) {
                crate::i18n::t("card.behind.clock")
            } else {
                ""
            };
            let said = crate::i18n::tf(
                "card.behind",
                &[("n", &behind.to_string()), ("clock", clock)],
            );
            choices.push(rano::agent::pane::faint(rano::agent::text::trim_to(
                &format!("  {said}"),
                w,
            )));
        }
        // And the way to step away from it without answering: its own row, so a narrow card trims
        // the line above and not this, and on every decision card the composer has the keys under -
        // while the card has them, Esc is the way back to the prompt and the hint row above says so.
        if !self.card_focus {
            choices.push(rano::agent::pane::faint(rano::agent::text::trim_to(
                &format!("  {}", put_away_hint()),
                w,
            )));
        }
        // The diff last in the content half, so the facts above it stay on the first screenful.
        let mut content = text_rows(&content, p);
        content.extend(self.card_diff_rows(d, w));
        let pinned = text_rows(&choices, p);
        // The grant sentence is explanatory: it is drawn only where the pane holds the whole card and
        // the frame's chrome, and dropped below that so the content viewport keeps its rows for the
        // evidence.
        let short = !self.pane_holds_card(content.len() + pinned.len(), h);
        if short && let Some(range) = grant_at {
            content.drain(range);
        }
        (content, pinned, short)
    }

    /// Whether the pane is tall enough to hold a card of `card_rows` whole with the frame's chrome
    /// at the ladder's fullest: the header (`HEADER_MIN_ROWS`), the turn's status row, the boxed
    /// composer and the hint bar, with the row of transcript the ladder keeps left over. This is
    /// `fit_ladder`'s stopping condition read from the layout code, so a card can give up its
    /// explanatory rows before the ladder gives up the composer's box for them.
    fn pane_holds_card(&self, card_rows: usize, h: usize) -> bool {
        let header =
            usize::from(h >= crate::ui::screen::HEADER_MIN_ROWS && !self.session_id.is_empty());
        let boxed_composer = 2 + self.editor.height(self.composer_cols(), h);
        // The turn's status row and the hint bar.
        let chrome = 2;
        card_rows + header + chrome + boxed_composer < h
    }

    /// Whether *no oracle was consulted* tells the operator anything: only where this session's
    /// mode has a model decide (`automode`), or the mode is not known. A relayed card's asker runs
    /// under its own mode, which this head does not know.
    fn oracle_matters(&self, d: &OpenDecision) -> bool {
        if relayed_role(d).is_some() {
            return false;
        }
        let mode = self.mode_current();
        let mode = mode.trim();
        mode.is_empty() || mode.starts_with("automode")
    }

    /// The card's facts, in rano's words: the ask and target, whose call it is, the files it would write, layer A's
    /// reading, the model's reason, the guard's verdict, the ladder with this head's highlighted row, and the deadline.
    /// `decision_card` drops rano's ladder rows for this head's; nothing here preselects an option.
    pub(crate) fn decision_view(&self, d: &OpenDecision) -> card::DecisionCard {
        use letibot_sessionlog::event::{OnTimeout as T, OptionKind as K};
        card::DecisionCard {
            kind: d.kind.clone(),
            summary: d.summary.clone(),
            target: d.target.clone(),
            // A relayed card's asker is drawn by `decision_card`, by role and not by id and brief - and
            // a board question's by its seat, in the header above the question.
            subagent: d
                .subagent
                .as_ref()
                .filter(|_| relayed_role(d).is_none() && board_asker(d).is_none())
                .map(|s| card::SubagentAsk {
                    // The child by its name when this head knows one (`fix-login · …tail`).
                    handle: match self.child_label(&s.handle) {
                        named if named.contains(" · ") => named,
                        _ => s.handle.clone(),
                    },
                    task: s.task.clone(),
                }),
            write_targets: d
                .write_targets
                .iter()
                .map(|t| card::WriteTarget {
                    path: t.path.clone(),
                    unresolved: t.unresolved,
                })
                .collect(),
            // A reading that found nothing is left off, and so is the clause that explains it. A
            // board question's row and relay paragraph are left off too: the header names the seat.
            detail: match reading_is_empty(&d.detail) || board_asker(d).is_some() {
                true => String::new(),
                false => d.detail.clone(),
            },
            access: match reading_is_empty(&d.detail) {
                true => String::new(),
                false => d.access.clone(),
            },
            because: match board_asker(d) {
                Some(_) => String::new(),
                None => d.because.clone(),
            },
            advice: d.advice.as_ref().map(model_advice),
            options: d
                .options
                .iter()
                .enumerate()
                .map(|(i, o)| card::DecisionOption {
                    label: numbered(i, &o.label),
                    option_id: o.option_id.clone(),
                    kind: match o.kind {
                        K::AllowOnce => card::OptionKind::AllowOnce,
                        K::AllowSession => card::OptionKind::AllowSession,
                        K::AllowAlways => card::OptionKind::AllowAlways,
                        K::RejectOnce => card::OptionKind::RejectOnce,
                        K::RejectAlways => card::OptionKind::RejectAlways,
                    },
                })
                .collect(),
            choices: d.choices.iter().map(|c| row_body(c)).collect(),
            selected: self.sel,
            deadline_ms: d.deadline,
            now_ms: self.now_ms,
            on_timeout: match d.on_timeout {
                T::Deny => card::OnTimeout::Deny,
                T::Allow => card::OnTimeout::Allow,
                T::Ask => card::OnTimeout::Ask,
            },
        }
    }

    /// The whole card as one list, for the callers that want it whole: the fit loop in
    /// [`App::screen`] does not, because the split happens there, so this is the transcript's shape
    /// and the tests' entry point rather than the drawing path.
    #[cfg(test)]
    pub(crate) fn decision_lines(&self, d: &OpenDecision, w: usize) -> Vec<String> {
        // The card whole: no pane to be short of.
        let (mut content, choices, _) = self.decision_card(d, w, usize::MAX);
        content.extend(choices);
        content
    }

    /// Put the card's window where a value's rows are, when the cursor has moved and left it. `room`
    /// is the whole viewport the fit ladder granted, one row of which the seam spends - read the same
    /// way `card_window` reads it, so a value near the end can still be brought fully into view.
    pub(crate) fn card_scroll_into(&mut self, span: std::ops::Range<usize>, room: usize) {
        let shown = room.saturating_sub(1).max(1);
        if span.start < self.dec_scroll {
            self.dec_scroll = span.start;
        } else if span.end > self.dec_scroll + shown {
            self.dec_scroll = span.end.saturating_sub(shown);
        }
    }

    /// The card's content as a window: `room` rows, seam included; returns the lines to draw and the
    /// scroll used. The seam says how many lines are out of view - never "there is more" - and the
    /// scroll is clamped here, since the drawn length is a function of the width and the fold.
    pub(crate) fn card_window(
        &mut self,
        _w: usize,
        content: &[String],
        room: usize,
    ) -> (Vec<String>, usize) {
        let win = crate::ui::render::card_window_lines(content, room, self.dec_scroll, &self.cfg);
        self.dec_content_len = win.len;
        if content.is_empty() || room == 0 {
            self.dec_content_room = 0;
            self.dec_scroll = 0;
            return (Vec::new(), 0);
        }
        self.dec_content_room = win.shown;
        self.dec_scroll = win.scroll;
        (win.lines, win.scroll)
    }
}

/// The ask with its target taken off the end - rano's `ask_without_target`, which the card lays its
/// headline out with; here for the tests that pin it.
#[cfg(test)]
pub(crate) use rano::agent::decision::ask_without_target;

/// The two reasons a settled decision carries, labelled as whose they are - rano's
/// `decision_detail`, which the tool card and the settled row both draw through, asked of this
/// head's own decision. Here for the tests that pin what it says.
#[cfg(test)]
pub(crate) fn decision_detail(d: &SettledDecision, w: usize) -> Vec<String> {
    rano::agent::decision::decision_detail(&crate::ui::settled_decision(d), w)
}
