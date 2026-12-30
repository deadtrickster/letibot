//! A tool's result row: the header, the diff or the payload's window, the decision that gated it,
//! and the picture it returned - drawn by `rano::agent::tool_row` from the transcript row. The row's
//! own rules live there; here is the head's half: the facts mapped on, and a foreign program's bytes.

use crate::ui::render::{row_strings, visible_width};
use crate::ui::*;
use letibot_sessionlog::view::SnapshotItem;
use letibot_transcript::TranscriptItem;
use rano::agent::text::ellipsise_left;
use rano::agent::tool_row::ToolRow;

use super::payload_code;
use letibot_ui::text::without_control_lines;

/// The header's ` · N line(s)` clause as rano wrote it: the payload's line count, which an edit's
/// header has replaced with its change's ([`super::call::change_words`]). Read off the PLAIN row and
/// replaced in the painted one: rano puts the clause in one span, so its escapes sit outside it.
fn count_clause(plain: &str) -> Option<String> {
    let at = plain.rfind(" line")?;
    let end = if plain[at..].starts_with(" lines") {
        at + " lines".len()
    } else {
        at + " line".len()
    };
    let dot = plain[..at].rfind(" · ")?;
    // ` · ` is four bytes, not three: the dot is U+00B7.
    let digits = &plain[dot + " · ".len()..at];
    (!digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()))
        .then(|| plain[dot..end].to_string())
}

/// The line an edit refusal puts before the text it searched for (`builtins/edit.rs`).
const LOOKED_FOR: &str = "looked for:";

/// The tool whose call is an exchange with a person (`harnessd`'s `ASK_USER_QUESTION`).
const ASK_USER_QUESTION: &str = "ask_user_question";

/// The payload's own `outcome: <word>` line when the card's header already says that word. rano
/// drops the markers and the reason line; this is the head's third filter, and [`folded_rest`]
/// applies it too so `+N lines` counts what was folded. A different word than the header's stays.
fn restates_outcome(line: &str, word: &str) -> bool {
    let Some(rest) = line.trim().strip_prefix("outcome:") else {
        return false;
    };
    let rest = rest.trim();
    rest == word
        || rest
            .strip_prefix(word)
            .is_some_and(|r| r.trim_start().starts_with('—'))
}

/// The payload's first line after any `<<<…>>>` marker, when it is the envelope's own `outcome:`
/// line for this row's word: `ToolResult::render` writes it there, ahead of the notes and the body,
/// and only for an outcome that did not succeed. A later `outcome:` line is a tool's own field -
/// `ask_user_question` writes `outcome: ok` in its exchange - and is not this line.
fn envelope_outcome_line(payload: &str, word: &str) -> bool {
    envelope_outcome_at(payload, word).is_some()
}

/// Where [`envelope_outcome_line`]'s line is, as an index into `payload.lines()`.
fn envelope_outcome_at(payload: &str, word: &str) -> Option<usize> {
    payload
        .lines()
        .enumerate()
        .find(|(_, l)| !rano::agent::text::is_envelope(l))
        .filter(|(_, l)| restates_outcome(l, word))
        .map(|(i, _)| i)
}

/// How many of the rows a call asked for its card lists. The card is a glance; past this the list
/// says how much of it is not on the screen - the rule `markdown_card` caps its excerpt by.
const ASKED_ROWS: usize = 12;

/// How wide one listed row is cut. A row whose content is a whole paragraph is the paragraph's, not
/// the card's; the rest of it is in the transcript row above, which has the call whole.
const ASKED_ROW_CHARS: usize = 100;

/// How far above a result row to look for the assistant row that proposed the call. The answer is
/// one round away; the bound is only so a row with no round above it costs a bounded walk.
const ASKED_LOOKBACK_ROWS: usize = 64;

/// The keys whose arrays are edges rather than rows: a `wait_on` entry names the row an edge hangs
/// on and the job it waits for, and listing those as "rows asked for" would read as a second todo
/// list of things nobody asked the board to do.
const EDGE_KEYS: [&str; 2] = ["wait_on", "needs"];

/// The rows the call behind a result row asked for, read off the assistant row that proposed it: a
/// result carries how a call ended, never its arguments, so a refusal would show with nothing to
/// refuse. Empty for a success, for arguments with no rows, and for a call with no round above it.
pub(crate) fn rows_asked(items: &[SnapshotItem], at: usize) -> Vec<String> {
    let Some(TranscriptItem::ToolResult {
        call_id, outcome, ..
    }) = items.get(at).and_then(|it| it.item.as_ref())
    else {
        return Vec::new();
    };
    if matches!(outcome, letibot_transcript::ToolOutcome::Ok) {
        return Vec::new();
    }
    (0..at)
        .rev()
        .take(ASKED_LOOKBACK_ROWS)
        .find_map(|i| match items[i].item.as_ref() {
            Some(TranscriptItem::Assistant { tool_calls, .. }) => Some(
                tool_calls
                    .iter()
                    .find(|c| &c.id == call_id)
                    .map(|c| rows_in_arguments(&c.arguments))
                    .unwrap_or_default(),
            ),
            _ => None,
        })
        .unwrap_or_default()
}

/// Whether a tool's payload is what a command printed: letibot's `bash` and the claude engine's
/// `Bash`, and the tools of each that read a background job's output.
fn prints_a_command(tool: &str) -> bool {
    matches!(
        tool,
        "bash" | "Bash" | "job_output" | "job_wait" | "BashOutput" | "TaskOutput"
    )
}

/// The command line behind a bash result row, whole and alone: a display target joins the call's
/// other arguments to it. Off the assistant row that proposed the call, or the person's `!` line.
pub(crate) fn command_run(items: &[SnapshotItem], at: usize) -> Option<String> {
    let Some(TranscriptItem::ToolResult {
        name,
        call_id,
        origin,
        ..
    }) = items.get(at).and_then(|it| it.item.as_ref())
    else {
        return None;
    };
    if !prints_a_command(name) {
        return None;
    }
    if matches!(
        origin,
        Some(letibot_transcript::CallOrigin::Operator { .. })
    ) {
        let Some(TranscriptItem::User { parts, .. }) = items[..at].last()?.item.as_ref() else {
            return None;
        };
        let [letibot_transcript::UserPart::Text { text }] = parts.as_slice() else {
            return None;
        };
        return text.strip_prefix('!').map(|c| c.trim().to_string());
    }
    let calls = items[..at]
        .iter()
        .rev()
        .take(ASKED_LOOKBACK_ROWS)
        .find_map(|it| match it.item.as_ref() {
            Some(TranscriptItem::Assistant { tool_calls, .. }) => Some(tool_calls),
            _ => None,
        })?;
    let call = calls.iter().find(|c| &c.id == call_id)?;
    let arguments: serde_json::Value = serde_json::from_str(&call.arguments).ok()?;
    Some(arguments.get("command")?.as_str()?.to_string())
}

/// The lists of rows in a call's arguments, as the card's lines: any top-level array whose elements
/// are objects that say what they are (`content`). That is `todo_write`'s `todos`, `update`,
/// `operator` and `postponed`, and it is almost nothing else the head runs - `pids`, `hosts` and
/// `skills` are arrays of scalars, and an `edit` carries prose rather than rows.
///
/// The arguments are the call's own JSON text, as the transcript row carries it; one that does not
/// parse lists nothing, which is what a card with nothing to show does.
fn rows_in_arguments(arguments: &str) -> Vec<String> {
    let Ok(serde_json::Value::Object(map)) = serde_json::from_str::<serde_json::Value>(arguments)
    else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (key, value) in map {
        let serde_json::Value::Array(rows) = value else {
            continue;
        };
        if EDGE_KEYS.contains(&key.as_str()) || !rows.iter().any(|r| row_asked(r).is_some()) {
            continue;
        }
        out.push(format!(
            "asked for {} row{} in `{key}`:",
            rows.len(),
            if rows.len() == 1 { "" } else { "s" }
        ));
        for r in rows.iter().take(ASKED_ROWS) {
            let Some(text) = row_asked(r) else {
                continue;
            };
            // The state rides along when the row has one: which of them the call meant to move is
            // half of what a rejected write is about.
            let status = r
                .get("status")
                .and_then(|s| s.as_str())
                .or_else(|| r.get("kind").and_then(|s| s.as_str()));
            out.push(match status {
                Some(s) => format!("· {text} [{s}]"),
                None => format!("· {text}"),
            });
        }
        if rows.len() > ASKED_ROWS {
            out.push(format!(
                "… {} rows more not listed",
                rows.len() - ASKED_ROWS
            ));
        }
    }
    out
}

/// What one row of a list was asked to say, cut to what a card row can hold.
fn row_asked(row: &serde_json::Value) -> Option<String> {
    row.as_object()?
        .get("content")
        .and_then(|c| c.as_str())
        .filter(|c| !c.trim().is_empty())
        .map(|c| {
            let mut out: String = c.chars().take(ASKED_ROW_CHARS).collect();
            if out.chars().count() < c.chars().count() {
                out.push('…');
            }
            out
        })
}

/// The one line an image tool result is drawn as where the terminal draws no pictures at all (no
/// graphics protocol): the size and the key that opens the picture whole.
pub(crate) fn picture_summary_line(m: &letibot_transcript::media::Media) -> String {
    match (m.width, m.height) {
        (Some(w), Some(h)) => format!(
            "{} {w}×{h} · {} KiB · ctrl-v opens it",
            m.mime,
            m.bytes / 1024
        ),
        _ => format!("{} · {} KiB · ctrl-v opens it", m.mime, m.bytes / 1024),
    }
}

pub(crate) fn tool_result_row_lines(
    it: &SnapshotItem,
    item: &TranscriptItem,
    ctx: &ItemCtx<'_>,
    newest: bool,
    ind: usize,
) -> (RowClass, Vec<String>) {
    let ItemCtx {
        cfg,
        tools,
        targets,
        command,
        elapsed_ms,
        edits: live_edits,
        decision,
        diff_split,
        payload_view,
        payload_max,
        window_rows,
        ..
    } = *ctx;
    let TranscriptItem::ToolResult {
        name,
        outcome,
        payload,
        call_id,
        edits: row_edits,
        origin,
        media,
        // Read off the row into `App::call_ms` and `App::call_decisions`, which this card is handed.
        ran_ms: _,
        decision: _,
        blobs: _,
    } = item
    else {
        unreachable!("tool_result_row_lines is handed only ToolResult rows");
    };
    // The payload's first line, kept before the payload is drawn: a document's card names the file
    // the call read, and a row with no display target has only this to name it by.
    let first_line = payload.lines().next().unwrap_or("").to_string();
    // The payload's text, kept before it is drawn: a markdown card reads the document out of it, and
    // below this line the name `payload` is the window's rows rather than the text they came from.
    let payload_text = payload.as_str();
    // The picture itself, where the terminal can draw one (kitty graphics, Unicode placeholders):
    // rows of text the terminal fills with the image the head uploaded under this row's id. PNG only,
    // because the protocol takes it as it is; every other format keeps the line the payload says.
    let picture: Vec<rano::render::Line> = match media {
        Some(m) if m.mime == "image/png" && cfg.images => {
            let (cols, rows) = rano::term::graphics::image_cells(
                m.width,
                m.height,
                rano::term::graphics::image_box(cfg.width),
            );
            rano::term::graphics::image_lines(
                rano::term::graphics::image_id(&it.item_id),
                cols,
                rows,
            )
        }
        Some(m) if m.mime == "image/png" => {
            vec![rano::render::Line::new(vec![rano::render::Span::raw(
                picture_summary_line(m),
            )])]
        }
        _ => Vec::new(),
    };
    // The row's own excerpts when it has them: every row the runtime builds carries the same bounded
    // pairs the event does, so a row read out of a store draws its diffs without this head having
    // watched the call run. The live copy wins when both exist - it is what this head saw.
    let edits: &[letibot_transcript::ToolEditExcerpt] = if live_edits.is_empty() {
        row_edits
    } else {
        live_edits
    };
    let edit = edits.first();
    // A write that changed nothing is not `Wrote`: the tool pushes an excerpt for every write it
    // makes, so an `ok` writer with none touched no file, and the reason for that is the row.
    let unchanged = crate::ui::unchanged_write(name, edits, outcome);
    // The envelope is the model's, so it is noise on a screen. What is left is the command's own
    // bytes, drawn as code where the payload has a language and by `letibot_ui::ansi::line` where a
    // program coloured them itself (see [`payload_lines`]).
    // The envelope's `outcome:` line is the header's word a second time: the header carries
    // the word, rano draws the reason under it, and this line repeated both. Dropped here, where the
    // payload is laid out, so the fold, the seam's count and the window all see one text.
    let word = display_outcome(outcome).word();
    // A leticode tool called from inside Claude Code answers in the bridge's JSON: folded, the
    // row draws one line of it, and `/t` shows the JSON whole.
    let json_line = (!tools.is_open())
        .then(|| bridge_json_summary(name, payload))
        .flatten();
    let mut sentences: Vec<&str> = match &json_line {
        Some(line) => vec![line.as_str()],
        None => payload.lines().collect(),
    };
    if let Some(at) = envelope_outcome_at(payload, word).filter(|_| json_line.is_none()) {
        sentences.remove(at);
    }
    let sentences = if unchanged {
        reason_first(&sentences)
    } else {
        sentences
    };
    // The command the call ran, or the file it read: this row draws what that produced, so the
    // call's own target is the one place its language is stated rather than guessed.
    // A command's output is code only when it is one file's text; its own shape is no evidence.
    let shell = prints_a_command(name);
    let named = if shell {
        command
    } else {
        targets.get(call_id).map(String::as_str)
    };
    let code = !shell || command.and_then(payload_code::command_lang).is_some();
    let colour = !unchanged && cfg.color && code;
    // A call that did not succeed answers in the tool's prose; only what follows its `looked for:`
    // line is the target's text, so only that is drawn in the target's language.
    let failed = !matches!(display_outcome(outcome), rano::agent::outcome::Outcome::Ok);
    let payload = match sentences.iter().position(|l| l.trim() == LOOKED_FOR) {
        Some(at) if failed => {
            let mut lines = payload_lines(&sentences[..=at], false, None);
            lines.extend(payload_lines(&sentences[at + 1..], colour, named));
            lines
        }
        _ if failed => payload_lines(&sentences, false, None),
        _ => payload_lines(&sentences, colour, named),
    };
    let p = cfg.palette();
    let w = cfg.width.saturating_sub(ind).max(20);
    // A call the person ran says so: a tool row names its call and never its author, which is right
    // for the model - one proposer - and wrong for the person's, so an operator-origin row wears
    // `user_block`'s own bar and role, a GLYPH because under `Palette::None` colour alone says nothing.
    let operator = matches!(
        origin,
        Some(letibot_transcript::CallOrigin::Operator { .. })
    );
    let shown = if unchanged {
        UNCHANGED.to_string()
    } else {
        ctx.cards.verb(name, edit)
    };
    // Whether the word is the shared label table's and not the id's. The row's raw id then belongs in
    // its details, and the call's own target stands: the table rewords an id, where `notes` rewords a
    // call into an edit card whose subject is the file.
    let from_table =
        letibot_transcript::tool_labels::tool_label(name).as_deref() == Some(shown.as_str());
    let target = match targets.get(call_id) {
        // An edit card names its file, and a note's target is its stem and its text. A verb this
        // head chose because nothing was written is not one of those: the call's own target stands.
        _ if shown != *name && !unchanged && !from_table => {
            edit.map(|e| e.path.clone()).unwrap_or_default()
        }
        Some(t) if !t.is_empty() => t.clone(),
        _ => String::new(),
    };
    let verb = rano::agent::card::Verb::of(&shown);
    // An edit draws its diff, not the tool's prose - when this head holds both sides; a
    // row it did not watch keeps the prose, which is the `Replayed` rule. The fold is the head's
    // own: the rows handed to the widget are the ones the card has room for, and `folded` is what
    // fell under the cut, said once in the seam under the card.
    let (diff, folded) = edit
        .filter(|_| verb.is_an_edit())
        .map_or((None, None), |e| {
            if tools.is_open() {
                // Open: every row the renderer gave the row, wrapped as it wrapped them.
                return (
                    Some(crate::ui::edit_diff_rows(
                        e,
                        w.saturating_sub(2),
                        cfg,
                        diff_split,
                        crate::ui::OPEN_DIFF_ROWS,
                    )),
                    None,
                );
            }
            let (d, h) = crate::ui::edit_diff_folded(
                e,
                w.saturating_sub(2),
                cfg,
                diff_split,
                &target,
                CARD_ROWS,
            );
            (Some(d), h)
        });
    // And a change DETECTED after a command draws one too - below the command's own output rather
    // than instead of it, since the body is what the command SAID and the change is a second thing.
    // The verb is `Ran`, so rano will not draw the panel: [`detected_diff_rows`] is this head's half.
    let detected = (!edits.is_empty()).then(|| {
        detected_diff_rows(
            edits,
            DiffRows {
                target: &target,
                width: w.saturating_sub(2),
                cfg,
                diff_split,
                fold: tools,
                under_a_panel: verb.is_an_edit(),
            },
        )
    });
    // The document card's name, read before `target` moves into the row below.
    let doc_name = media
        .as_ref()
        .filter(|m| m.is_document())
        .map(|_| crate::ui::transcript::pdf::tool_name(&target, &first_line));
    // A markdown file this call read: the card is the reading of the payload, and the payload keeps
    // the text whole. Only a `read` of a name that says markdown, and only when the row carries no
    // document - a PDF is the document card's, whatever its name says.
    let md_file = (media.is_none() && name == "read" && !payload_text.is_empty())
        .then(|| crate::ui::transcript::markdown_card::of_target(&target).map(str::to_string))
        .flatten();
    // The payload's own window: `payload_view` carries *which* row, because several
    // payloads can be unfolded on one screen and a bare offset would page all of them.
    let window = payload_view
        .filter(|(id, _)| *id == it.item_id.as_str())
        .map(|(_, page)| page);
    let row_w = cfg.width.saturating_sub(ind);
    let build = |target: String| ToolRow {
        target,
        elapsed_ms,
        operator,
        diff: diff.clone(),
        decision: decision.map(crate::ui::settled_decision),
        picture: picture.clone(),
        // The file, as a link (OSC 8) where the terminal speaks it: the full target the
        // shortened subject stands for, so a click opens the file and not `…/app.rs`.
        link_root: cfg.links.clone(),
        fold: tools.into(),
        window,
        window_rows,
        body_lines: cfg.budget.body_lines,
        newest,
        // The step is the head's, applied to the strings, outside the row's own register: a payload
        // row is drawn as its dim body with the step in front of it, and a step taken inside the line
        // would put the step under the dim - the same columns, but not the same bytes.
        indent: 0,
        ..ToolRow::new(
            &shown,
            call_id,
            crate::ui::display_outcome(outcome),
            payload.clone(),
        )
    };
    let count_the_change = edit.filter(|_| verb.is_an_edit() && !unchanged);
    let row = build(target.clone());
    let layout = row.layout(row_w);
    if let (Some(max), Some(cell)) = (layout.max_page, payload_max) {
        cell.set(max);
    }
    let mut rendered = row_strings(&layout.lines, p);
    // An edit's header counts its CHANGE, not the tool's prose: rano's ` · N lines` is the payload's
    // line count, and a write's payload is one line of prose however long the file (`Wrote
    // test_calc.py · 1 line` for 28 lines, the 12-24 sweep's tui-05). The clause is rewritten on
    // the drawn row, like `/t unfolds it` below; a clause that grew has its columns taken from the
    // subject, which is what rano would have done with the count itself.
    if let Some(e) = count_the_change {
        let words = crate::ui::transcript::call::change_words(e);
        if let Some(old) = count_clause(&without_control_lines(&rendered[0])) {
            // The count and its noun, without the ` · ` that introduces them.
            let clause = old.trim_start_matches([' ', '·']);
            let grew = visible_width(&words).saturating_sub(visible_width(clause));
            let spare = row_w.saturating_sub(visible_width(&without_control_lines(&rendered[0])));
            // Only a row with no room for the longer clause gives up columns of its subject, and
            // only as many as it lacks: a short row keeps `notes.txt` whole.
            if grew > spare {
                let shorter = ellipsise_left(
                    &target,
                    visible_width(&target).saturating_sub(grew - spare).max(8),
                );
                let layout = build(shorter).layout(row_w);
                rendered = row_strings(&layout.lines, p);
            }
            if let Some(old) = count_clause(&without_control_lines(&rendered[0])) {
                // The clause keeps its ` · `: the count and its noun are the row's to change.
                let prefix = old.len() - clause.len();
                rendered[0] = rendered[0].replacen(&old, &format!("{}{words}", &old[..prefix]), 1);
            }
        }
    }
    // `… +N lines · /t unfolds it` is rano's, and it names the verb's word for the state the head
    // holds: with the fold already open `/t` takes the rest AWAY, so a row that still elides has to
    // say so. The clause is a word and not a count, so it is rewritten and nothing is re-measured.
    if tools.is_open() {
        for l in &mut rendered {
            if l.contains("· /t unfolds it") {
                *l = l.replace("· /t unfolds it", "· /t folds it");
            }
        }
    }
    // A question's card is its header, folded: every other tool's folded card keeps its first payload
    // line and the seam, because there that line is the only place the result is on the screen - but
    // this one's result is the exchange, which is the `asked` line and the person's answer right below.
    if name == ASK_USER_QUESTION && window.is_none() && !tools.is_open() && rendered.len() > 1 {
        rendered.truncate(1);
    }
    // What the card's own fold cut, said once under the rows it drew: the change first, so the
    // reader sees whether what is hidden is the part they came for.
    if let Some(h) = folded {
        // Fully named: below, `row` is the widget, not the row-writer. The two columns are the
        // diff's own indent, which the widget gives its rows and this line has to take itself.
        rendered.push(crate::ui::render::row(&h.seam_row(2, row_w, "/t"), p));
    }
    if let Some(rows) = detected {
        rendered.extend(rows);
    }
    // The rows the call asked for, under the failure that refused them. The payload says how
    // a call ended; on a card that refused its own argument it never says what the argument was.
    // The head's half, drawn under the row's card and never instead of it - `markdown_card`'s rule.
    if !ctx.asked.is_empty() {
        rendered.extend(row_strings(&asked_card(ctx.asked, w), p));
    }
    // A document this call read: the page card under the row's own card. The call's target names it,
    // and the payload's first line does when the row has none - a `read` of a pdf says its path there.
    if let (Some(document), Some(name)) = (
        media.as_ref().filter(|m| m.is_document()),
        doc_name.as_deref(),
    ) {
        let at = rendered.len();
        rendered.extend(crate::ui::transcript::pdf::tool_card(
            &it.item_id,
            document,
            name,
            at,
            ctx,
        ));
    }
    // A markdown file this call read: the header and the first lines of it, rendered as the reply
    // above it is. Under the row's own card and never instead of it - the payload is the text, and
    // this is the reading of it.
    if let Some(file) = md_file.as_deref() {
        let at = rendered.len();
        rendered.extend(crate::ui::transcript::markdown_card::tool_card(
            &it.item_id,
            file,
            &crate::ui::transcript::markdown_card::body_of(payload_text),
            at,
            w,
            ctx,
        ));
    }
    // A model or video this call read: the card rano draws under the tool row. The call's target
    // names the file, or its media names the type.
    {
        let at = rendered.len();
        rendered.extend(crate::ui::transcript::media::tool_card(
            &it.item_id,
            at,
            ctx,
        ));
    }
    // A draw.io file this call read or wrote: its picture card, the one a ```drawio fence gets.
    {
        let at = rendered.len();
        let named = targets.get(call_id).map(String::as_str).unwrap_or("");
        rendered.extend(crate::ui::transcript::mermaid::file_card(
            &it.item_id,
            name,
            named,
            at,
            ctx,
        ));
    }
    // The exact id the header's words stand for, and only with the fold open: the folded row's point
    // is that it does not read `mcp__github__create_issue`, and an unfolded one has to be traceable
    // to the tool it names - the split the head-api fence makes between `label` and `name`.
    if tools.is_open() && from_table {
        rendered.extend(row_strings(
            &[rano::render::Line::new(vec![rano::render::Span::role(
                format!("· {name}"),
                rano::style::Role::Faint,
            )])],
            p,
        ));
    }
    // The whole of a call whose arguments are prose the header cut short - a child's brief, a
    // message sent to a child. The clause says the words exist and names both doors onto them. Under
    // the row's card and never instead of it (`asked_card`'s rule), and LAST: `App::brief_rows_in`
    // claims exactly the row's last line, so a clause drawn anywhere else is a door on nothing.
    if let Some(brief) = ctx.call_brief {
        rendered.extend(row_strings(
            &[call_clause(brief.text.chars().count()).into()],
            p,
        ));
    }
    (RowClass::Activity, step_in(rendered, ind))
}

/// One line for the room's JSON answer (`room say`, `room_inbox`, the bridge's `room_say`, ...):
/// the words letibot's own `room` tool would have said. The room answers the same way whichever
/// door the call came through, and a row of raw JSON is not a message a session sent. `None` for
/// any other tool or a payload that is not one JSON object.
pub(crate) fn bridge_json_summary(name: &str, payload: &str) -> Option<String> {
    let bridge = match letibot_transcript::tool_labels::mcp_parts(name) {
        Some((server, _)) => server.contains("leticode"),
        // letibot's own `room` tool: the same answer, and the same reason not to print it raw.
        None => name == "room",
    };
    if !bridge {
        return None;
    }
    let v: serde_json::Value = serde_json::from_str(payload.trim()).ok()?;
    let o = v.as_object()?;
    let kind = o.get("type").and_then(|t| t.as_str()).unwrap_or("answer");
    let count = |key: &str| o.get(key).and_then(|r| r.as_array()).map(Vec::len);
    let plural = |n: usize, one: &str| format!("{n} {one}{}", if n == 1 { "" } else { "s" });
    let mut line = match kind {
        "said" => {
            let m = o.get("message");
            let seq = m
                .and_then(|m| m["seq"].as_u64())
                .map(|n| format!(" #{n}"))
                .unwrap_or_default();
            let room = m.and_then(|m| m["room"].as_str()).unwrap_or("");
            let mut l = format!("said{seq}");
            if !room.is_empty() {
                l.push_str(&format!(" in [{room}]"));
            }
            if let Some(to) = m.and_then(|m| m["to"].as_str()).filter(|t| !t.is_empty()) {
                l.push_str(&format!(" to {to}"));
            }
            let woke: Vec<&str> = o
                .get("woke")
                .and_then(|w| w.as_array())
                .map(|w| w.iter().filter_map(|n| n.as_str()).collect())
                .unwrap_or_default();
            l.push_str(&format!(
                ", woke: {}",
                if woke.is_empty() {
                    "nobody".to_string()
                } else {
                    woke.join(", ")
                }
            ));
            // And the words that were sent: the header cuts the message at the row's width, and a
            // message this session sent is worth reading without opening the row for it.
            if let Some(t) = m
                .and_then(|m| m["text"].as_str())
                .map(str::trim)
                .filter(|t| !t.is_empty())
            {
                l.push_str(&format!(" · {}", t.replace(['\n', '\r'], " ")));
            }
            l
        }
        _ if count("by_me").is_some() || count("of_me").is_some() => format!(
            "{kind}: {} by me, {} of me",
            count("by_me").unwrap_or(0),
            count("of_me").unwrap_or(0)
        ),
        _ => match count("rows") {
            Some(n) => format!("{kind}: {}", plural(n, "row")),
            None => format!("{kind}: {}", plural(o.len(), "field")),
        },
    };
    line.push_str(" · /t shows the JSON");
    Some(line)
}

/// The tools whose call is mostly prose: a child's brief, and a message sent to a child. Every
/// other call's argument is a path, an id or a pattern, and its row shows the whole of it.
const PROSE_TOOLS: [&str; 3] = ["task", "task_start", "task_message"];

/// Shorter than this and the row's header still shows the whole at an ordinary width, so there is
/// nothing to open. The bound is the header's own: `layout` cuts a subject to the columns the row
/// has left, and a clause under eighty characters survives that cut.
const PROSE_MIN_CHARS: usize = 80;

/// A call whose arguments carry prose its row cannot show: the child it was aimed at, for the
/// popup's title, and the whole text.
pub(crate) struct CallBrief {
    /// The child the call names in its own arguments, or `None` when it names nobody.
    pub(crate) who: Option<String>,
    /// The prose whole, with the rest of the call's arguments under it.
    pub(crate) text: String,
}

/// The whole text a call carried, when its row could not show it. `task`, `task_start` and
/// `task_message` write a brief or a message into their arguments, and the result row's header shows
/// a cut of it: the operator reads `task_message a-child "The two revie…" · ok` and the words the
/// model sent are nowhere on the screen. Read back off the assistant row that proposed the call - the
/// same lookback `rows_asked` uses, because a result row says how a call ended and never what was
/// written into it.
///
/// `None` for every other tool, for prose short enough for the header, and for a row with no round
/// above it (an operator-run call).
pub(crate) fn call_brief(items: &[SnapshotItem], at: usize) -> Option<CallBrief> {
    let Some(TranscriptItem::ToolResult { name, call_id, .. }) =
        items.get(at).and_then(|it| it.item.as_ref())
    else {
        return None;
    };
    if !PROSE_TOOLS.contains(&name.as_str()) {
        return None;
    }
    (0..at)
        .rev()
        .take(ASKED_LOOKBACK_ROWS)
        .find_map(|i| match items[i].item.as_ref() {
            Some(TranscriptItem::Assistant { tool_calls, .. }) => Some(
                tool_calls
                    .iter()
                    .find(|c| &c.id == call_id)
                    .and_then(|c| brief_in_arguments(&c.arguments)),
            ),
            _ => None,
        })
        .flatten()
}

/// A call's arguments as a person reads them: the prose first and whole, then the rest of the
/// arguments as `key: value` lines. Raw JSON escapes every newline, which is what made the row's `…`
/// unreadable; the popup shows the message the model wrote, with the facts of the call under it.
///
/// `None` when no string in the arguments is long enough to need a door of its own.
fn brief_in_arguments(arguments: &str) -> Option<CallBrief> {
    let Ok(serde_json::Value::Object(map)) = serde_json::from_str::<serde_json::Value>(arguments)
    else {
        return None;
    };
    // The prose is the longest string the call carries - `prompt` for a spawn, `text` for a message
    // - and the only one whose cut left the row unreadable.
    let (key, prose) = map
        .iter()
        .filter_map(|(k, v)| v.as_str().map(|s| (k.as_str(), s)))
        .max_by_key(|(_, s)| s.chars().count())?;
    if prose.chars().count() < PROSE_MIN_CHARS {
        return None;
    }
    let mut text = prose.trim_end().to_string();
    // The rest of the call under it: which child, which role, which model. The header names some of
    // them; the popup that holds the words holds the call.
    let rest: Vec<String> = map
        .iter()
        .filter(|(k, _)| k.as_str() != key)
        .map(|(k, v)| {
            format!(
                "{k}: {}",
                match v {
                    serde_json::Value::String(s) => s.clone(),
                    other => other.to_string(),
                }
            )
        })
        .collect();
    if !rest.is_empty() {
        text = format!("{text}\n\n{}", rest.join("\n"));
    }
    // The child the call was aimed at, in its own spelling: `task` is the handle a message or a
    // result names, and `slug` the name a spawn gave.
    let who = ["task", "slug"]
        .iter()
        .filter_map(|k| map.get(*k).and_then(|v| v.as_str()))
        .find(|s| !s.trim().is_empty())
        .map(str::to_string);
    Some(CallBrief { who, text })
}

/// The clause under a call whose arguments the header cut short: that the words exist, how big they
/// are, and the two doors onto them. One function, because the row that says it and the key that
/// answers it are decided apart (`alt-t`, `App::brief_rows_in`).
pub(crate) fn call_clause(chars: usize) -> String {
    format!("· the whole {chars} chars of it · click it, or alt-t")
}

/// The payload's own sentences, the tool's before the harness's `[note]`s: a folded row shows one
/// line, and for a write that changed nothing the reason is the line worth the room.
fn reason_first<'a>(lines: &[&'a str]) -> Vec<&'a str> {
    let (harness, body): (Vec<&str>, Vec<&str>) = lines
        .iter()
        .copied()
        .partition(|l| l.starts_with("[note] ") || l.starts_with("[repaired] "));
    body.into_iter().chain(harness).collect()
}

/// A payload as the rows of its card: a spill seam drawn short, the rest in the roles of the whole
/// payload's one parse — and the text as it came when there is no grid. `named` is the command that
/// made it, which decides the language where the payload's own shape cannot.
fn payload_lines(sentences: &[&str], colour: bool, named: Option<&str>) -> Vec<rano::render::Line> {
    // What a terminal would show of each line, which for a line carrying control bytes is
    // `letibot_ui::ansi::line`'s own reading of it (`sanitize::pieces`: a control byte becomes a
    // space). The grid is built over THESE, so no tab reaches a span whose width would be a guess.
    let shown: Vec<std::borrow::Cow<'_, str>> = sentences.iter().map(|l| drawn_text(l)).collect();
    // A program that coloured its own output is `letibot_ui::ansi::line`'s and is never re-read as
    // code: two registers on one row, and the escape bytes are not the bytes a highlighter was
    // given. One decision for the whole payload, because its rows are one text.
    let coloured = sentences.iter().any(|l| carries_sgr(l));
    // A seam is a marker, not code: its row is [`seam_line`]'s, and the highlighter is handed an
    // empty line where one stands so that a `[...` cannot open a construct which colours the
    // payload under it. Emptied rather than dropped, because row N of the grid is row N here.
    let code: Vec<&str> = sentences
        .iter()
        .zip(&shown)
        .map(|(raw, shown)| {
            if letibot_transcript::seam::Seam::parse(raw).is_some() {
                ""
            } else {
                shown.as_ref()
            }
        })
        .collect();
    let grid = payload_code::grid(&code, colour && !coloured, named);
    sentences
        .iter()
        .zip(&shown)
        .enumerate()
        .map(|(n, (raw, shown))| {
            let roles = grid.as_ref().and_then(|g| g.get(n)).map(Vec::as_slice);
            payload_line(raw, shown.as_ref(), roles)
        })
        .collect()
}

/// A program that coloured its own text: an SGR's `ESC [`, and the C1 `CSI` that says the same.
fn carries_sgr(l: &str) -> bool {
    l.contains('\x1b') || l.contains('\u{9b}')
}

/// The characters a row may draw: the line as it came, or — for a line with a control byte in it —
/// the text `letibot_ui::ansi::line` would have drawn, control bytes read as the spaces they are.
fn drawn_text(l: &str) -> std::borrow::Cow<'_, str> {
    use letibot_transcript::sanitize::Piece;
    if !l.chars().any(char::is_control) {
        return std::borrow::Cow::Borrowed(l);
    }
    let mut out = String::with_capacity(l.len());
    for piece in letibot_transcript::sanitize::pieces(l) {
        if let Piece::Text(t) = piece {
            out.push_str(&t);
        }
    }
    std::borrow::Cow::Owned(out)
}

/// One payload line as drawn. A spill seam is the model's sentence, too long for a row and read as
/// prose; it is drawn short and in its own role so the cut is visible where it is.
fn payload_line(raw: &str, shown: &str, roles: Option<&[rano::style::Role]>) -> rano::render::Line {
    // A note the harness put on a successful tool result is a warning: drawn in its own role so
    // the collapsed row says something went wrong without unfolding.
    if raw.starts_with("[note] ") {
        return rano::render::Line::new(vec![rano::render::Span::role(
            shown.to_string(),
            rano::style::Role::Warning,
        )]);
    }
    match letibot_transcript::seam::Seam::parse(raw) {
        Some(seam) => seam_line(&seam),
        None => match roles {
            Some(roles) => payload_code::line(shown, roles),
            None => letibot_ui::ansi::line(raw),
        },
    }
}

/// A blob id cut to what a person compares by eye; `read_blob` takes the full id from the row. A
/// legacy 16-hex spill hash is short already.
fn short_id(id: &str) -> &str {
    &id[..id.len().min(12)]
}

fn seam_line(seam: &letibot_transcript::seam::Seam) -> rano::render::Line {
    rano::render::Line::new(vec![rano::render::Span::role(
        format!(
            "··· {} · {} lines not shown · read_blob {} ···",
            crate::ui::render::bytes_human(seam.bytes as u64),
            seam.lines,
            short_id(&seam.hash)
        ),
        rano::style::Role::Info,
    )])
}

/// The rows a call asked for, as lines: the list's name in the seam's role, each row plain. One row
/// each - a card row is one row, and the transcript row above carries the call whole.
///
/// Set in by [`BODY_INSET`]: rano's own payload rows carry two columns of gutter under the header,
/// and these lines continue that column rather than starting a new one at the card's edge.
fn asked_card(asked: &[String], w: usize) -> Vec<rano::render::Line> {
    asked
        .iter()
        .map(|l| {
            let role = if l.starts_with("asked for ") || l.starts_with("… ") {
                rano::style::Role::Info
            } else {
                rano::style::Role::Plain
            };
            rano::render::Line::new(vec![rano::render::Span::role(
                format!(
                    "{BODY_INSET}{}",
                    crate::ui::render::trim_to(l, w.saturating_sub(2).max(4))
                ),
                role,
            )])
        })
        .collect()
}

/// How far the rows-asked list sits in from the card's own edge - the gutter rano's payload rows
/// carry, so the list reads as part of the card rather than a row of the transcript.
const BODY_INSET: &str = "  ";

/// The lines a FOLDED tool row leaves under its `… +N lines` seam: the marker's own count, and the rule
/// that says which row `ctrl-v` opens. Zero for a fold that keeps everything - one line rides the header,
/// an edit draws its diff, and a failed call with no sentence draws its whole body, `body_lines` of it.
pub(crate) fn folded_rest(it: &SnapshotItem, body_lines: usize) -> usize {
    let Some(TranscriptItem::ToolResult {
        name,
        payload,
        outcome,
        edits,
        ..
    }) = it.item.as_ref()
    else {
        return 0;
    };
    // The diff arm returns before the payload is laid out, so its own seam is the one this row
    // draws: `+N diff rows`, and `/t` is already the only key that reaches them.
    if !edits.is_empty() && rano::agent::card::Verb::of(name).is_an_edit() {
        return 0;
    }
    let shown = display_outcome(outcome);
    let kept = if !matches!(shown, rano::agent::outcome::Outcome::Ok) && shown.reason().is_none() {
        body_lines
    } else {
        1
    };
    // Counted the way rano counts it: envelope markers and a restated reason are gone before
    // either the count or the seam is worked out, and the head's own dropped first line with them.
    let word = shown.word();
    let dropped = usize::from(envelope_outcome_line(payload, word));
    payload
        .lines()
        .map(rano::agent::text::clean_line)
        .filter(|l| {
            !rano::agent::text::is_envelope(l) && !rano::agent::tool_row::restates_reason(l, &shown)
        })
        .count()
        .saturating_sub(dropped)
        .saturating_sub(kept)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A failed edit's stored payload opens with its `<<<TOOL_ERROR …>>>` marker, so the outcome
    /// line is the second line, and is still the header's word said again.
    #[test]
    fn the_outcome_line_behind_an_envelope_marker_is_found() {
        let payload = "<<<TOOL_ERROR 7d7344fa>>>\noutcome: failed — `old_string` is not in `a.py`\n\
                       Nothing was written.\n<<<END_TOOL_ERROR 7d7344fa>>>";
        assert_eq!(envelope_outcome_at(payload, "failed"), Some(1));
        assert_eq!(
            envelope_outcome_at("outcome: failed — x\nbody", "failed"),
            Some(0)
        );
        assert_eq!(
            envelope_outcome_at("<<<M>>>\nbody\noutcome: failed", "failed"),
            None
        );
    }

    /// The operator's own card: `sed -n` over a few lines of rano's Rust, a keyword, a string and a
    /// comment on it.
    const RUST: &str = r#"    pub fn spawn(&mut self, cmd: &mut Command) -> io::Result<Pty> {
        let mut master = 0;
        // openpty takes a winsize pointer now
        let what = "openpty";
"#;

    fn sentences(text: &str) -> Vec<&str> {
        text.lines().collect()
    }

    /// The roles the drawn line carries, top of each span's stack.
    fn roles(line: &rano::render::Line) -> Vec<rano::style::Role> {
        line.spans.iter().map(|s| s.style.top()).collect()
    }

    /// A drawn row as the reader sees it, escapes dropped.
    fn text(row: &str) -> String {
        crate::app::keyhints::cells(row).into_iter().collect()
    }

    #[test]
    fn a_spill_seam_is_drawn_short_and_in_its_own_role() {
        let seam = letibot_transcript::seam::Seam {
            bytes: 152_340,
            lines: 3_011,
            hash: "0123456789abcdef".into(),
            offset: 25_000,
        };
        let drawn = payload_lines(&[&seam.render()], true, None).remove(0);
        assert_eq!(
            drawn.plain(),
            "··· 148.8 KB · 3011 lines not shown · read_blob 0123456789ab ···"
        );
        assert!(
            drawn
                .spans
                .iter()
                .all(|s| s.style == rano::render::Style::of(rano::style::Role::Info))
        );
        assert_eq!(payload_lines(&["line 7"], true, None)[0].plain(), "line 7");
    }

    /// A harness note on an ok result is drawn in the warning role and sits on the collapsed row.
    #[test]
    fn a_note_line_is_warned_and_stays_on_the_collapsed_row() {
        let row = ToolRow::new(
            "room",
            "c1",
            rano::agent::outcome::Outcome::Ok,
            payload_lines(
                &[
                    "[note] @arango reached nobody - nearest: rano-session",
                    "said #1 in [host], woke: s-b",
                ],
                true,
                None,
            ),
        );
        let drawn = row.lines(120);
        assert!(
            drawn
                .iter()
                .any(|l| l.plain().contains("[note] @arango reached nobody")),
            "the note is not on the collapsed row: {drawn:?}"
        );
        let note = drawn
            .iter()
            .find(|l| l.plain().contains("[note] @arango reached nobody"))
            .expect("the note line");
        assert!(
            note.spans
                .iter()
                .filter(|s| s.content.contains("[note]"))
                .all(|s| s.style.top() == rano::style::Role::Warning),
            "the note is not drawn as a warning: {note:?}"
        );
    }

    /// The card the operator photographed: `Ran "cd rano && sed -n ..."` over Rust, drawn as code.
    /// Two roles on one line is what says the row is highlighted rather than plain.
    #[test]
    fn a_rust_payload_is_drawn_in_its_roles() {
        let payload = payload_lines(&sentences(RUST), true, None);
        let got = roles(&payload[3]);
        assert!(
            got.contains(&rano::style::Role::Keyword)
                && got.contains(&rano::style::Role::StringLit),
            "a keyword and a string on `let what = \"openpty\";`: {got:?}"
        );
        assert_eq!(payload[3].plain(), "        let what = \"openpty\";");
        assert!(
            roles(&payload[2]).contains(&rano::style::Role::Comment),
            "a comment is a comment: {:?}",
            roles(&payload[2])
        );
    }

    /// And the row is the same text it always was: a payload line is drawn whole, and neither the
    /// grid nor the ANSI walk may move a character of it.
    #[test]
    fn highlighting_moves_no_character_of_the_payload() {
        let plain: Vec<String> = payload_lines(&sentences(RUST), false, None)
            .iter()
            .map(|l| l.plain())
            .collect();
        let lit: Vec<String> = payload_lines(&sentences(RUST), true, None)
            .iter()
            .map(|l| l.plain())
            .collect();
        assert_eq!(plain, lit);
        assert_eq!(plain, sentences(RUST));
    }

    /// A command's output that is prose stays prose — that is every payload before this existed, and
    /// an unknown language is not a reason to paint anything.
    #[test]
    fn a_payload_with_no_language_is_drawn_plain() {
        let out = "   Compiling letibot-tui v0.6.0\n    Finished dev profile in 12.3s\n";
        let drawn = payload_lines(&sentences(out), true, None);
        for l in &drawn {
            assert!(
                l.spans
                    .iter()
                    .all(|s| s.style == rano::render::Style::new()),
                "not one role on {:?}: {:?}",
                l.plain(),
                l.spans
            );
        }
    }

    /// The operator's card: a `git status --short` listing, under a command whose last word is a
    /// `.rs`, so the block IS a Rust grid — and every path on it is drawn as the text it is, not
    /// as a division and a field. A code token that is not a path keeps its role.
    #[test]
    fn a_listings_paths_are_text_though_the_command_made_it_rust() {
        let body = " M crates/harnessd/src/harness.rs\n\
                    ?? crates/harnessd/src/mergequeue/new.rs\n\
                    M Cargo.toml\n";
        let cmd = "git status --short crates/harnessd/src/harness.rs";
        let drawn = payload_lines(&sentences(body), true, Some(cmd));
        for (n, line) in drawn.iter().enumerate() {
            let text = sentences(body)[n];
            assert_eq!(line.plain(), text, "not a byte of the payload moved");
            let mask = payload_code::plain_columns(text);
            let mut at = 0;
            for span in &line.spans {
                let end = at + span.content.chars().count();
                if (at..end).any(|i| mask.get(i).copied().unwrap_or(false)) {
                    assert_eq!(
                        span.style,
                        rano::render::Style::new(),
                        "a path span is plain: {:?}",
                        line.spans
                    );
                }
                at = end;
            }
        }
    }

    /// And the row the operator saw was a grid's, not a plain listing's: the status letter is
    /// still a type. So the test above is about the paths and not about the block going plain.
    #[test]
    fn the_same_listing_under_no_command_draws_no_role_at_all() {
        let body = " M crates/harnessd/src/harness.rs\n";
        let drawn = payload_lines(&sentences(body), true, Some("git status --short"));
        assert!(
            drawn[0]
                .spans
                .iter()
                .all(|s| s.style == rano::render::Style::new()),
            "a listing is no language: {:?}",
            drawn[0].spans
        );
    }

    /// A tab is a control byte, so the row has never drawn one: it draws the space `ansi::line` reads
    /// it as, and the roles come from that same text — a tab in a span would be a width nobody knows.
    #[test]
    fn a_tab_is_drawn_as_the_space_it_has_always_been() {
        let out = "func main() {\n\tx := 1\n}\n";
        let drawn = payload_lines(&sentences(out), true, None);
        assert_eq!(drawn[1].plain(), " x := 1", "the tab, read as a space");
        assert_eq!(
            drawn[1].plain(),
            letibot_ui::ansi::line(sentences(out)[1]).plain(),
            "and the same characters the ANSI walk would have drawn"
        );
        assert!(
            !drawn[1].spans.iter().any(|s| s.content.contains('\t')),
            "no span carries a tab: {:?}",
            drawn[1].spans
        );
    }

    /// A seam is a marker, not code: its own row is the short form, and the row under it keeps the
    /// roles the parse gave it — the `[...` does not open a construct that swallows the payload.
    #[test]
    fn a_seam_is_a_marker_and_the_code_under_it_is_still_code() {
        let seam = letibot_transcript::seam::Seam {
            bytes: 152_340,
            lines: 3_011,
            hash: "0123456789abcdef".into(),
            offset: 25_000,
        };
        let text = format!(
            "    pub fn spawn(&mut self) -> io::Result<()> {{\n{}\n    let what = \"openpty\";\n",
            seam.render()
        );
        let drawn = payload_lines(&sentences(&text), true, None);
        assert_eq!(drawn.len(), 3, "three rows in, three rows out");
        assert_eq!(
            drawn[1].plain(),
            "··· 148.8 KB · 3011 lines not shown · read_blob 0123456789ab ···",
            "the seam keeps the head's short form, never its own long sentence"
        );
        assert!(
            mapped(&drawn[1])
                .iter()
                .all(|r| *r == rano::style::Role::Info),
            "and it is one role, not code"
        );
        assert!(
            mapped(&drawn[2]).contains(&rano::style::Role::StringLit),
            "the row under it is still a string: {:?}",
            mapped(&drawn[2])
        );
    }

    /// The roles a drawn line wears, in order.
    fn mapped(line: &rano::render::Line) -> Vec<rano::style::Role> {
        line.spans.iter().map(|s| s.style.top()).collect()
    }

    /// A program that coloured its own output keeps its colours: the whole payload stays on the ANSI
    /// path, so nothing of it is re-read as code and no escape byte is handed to a grammar.
    #[test]
    fn a_payload_with_ansi_is_drawn_exactly_as_the_ansi_walk_draws_it() {
        let out = "\x1b[31mlet mut master = 0;\x1b[0m\n    pub fn spawn(&mut self) {}\n";
        let drawn = payload_lines(&sentences(out), true, None);
        for (n, l) in drawn.iter().enumerate() {
            let want = letibot_ui::ansi::line(sentences(out)[n]);
            assert_eq!(l.plain(), want.plain(), "row {n}, text");
            let (got, expect): (Vec<_>, Vec<_>) = (
                l.spans.iter().map(|s| s.style.clone()).collect(),
                want.spans.iter().map(|s| s.style.clone()).collect(),
            );
            assert_eq!(got, expect, "row {n}, byte for byte");
        }
        assert_eq!(drawn[0].plain(), "let mut master = 0;");
    }

    /// The wiring, through rano's own row: a highlighted payload row reaches the screen painted, and
    /// the header above it does not move.
    #[test]
    fn the_card_draws_the_colours_and_not_only_the_line() {
        let p = rano::style::Palette::terminal(false, false);
        let draw = |lit: bool| -> Vec<String> {
            let row = ToolRow::new(
                "bash",
                "c1",
                rano::agent::outcome::Outcome::Ok,
                payload_lines(&sentences(RUST), lit, None),
            );
            row_strings(&row.layout(120).lines, p)
        };
        let (plain, coloured) = (draw(false), draw(true));
        assert!(
            plain.len() > 1 && coloured.len() == plain.len(),
            "{coloured:?}"
        );
        assert_eq!(
            plain[0], coloured[0],
            "the header is the row's own business"
        );
        assert_eq!(text(&coloured[1]), text(&plain[1]), "the same characters");
        assert_ne!(
            plain[1], coloured[1],
            "the payload row is painted: {:?}",
            coloured[1]
        );
        assert!(
            coloured[1].matches('\x1b').count() > plain[1].matches('\x1b').count(),
            "a keyword, a function name and a type each open their own look: {:?}",
            coloured[1]
        );
    }
}
