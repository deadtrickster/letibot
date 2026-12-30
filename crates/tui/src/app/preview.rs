//! A markdown document in the conversation, as a card with a way in: where the last frame drew it,
//! and the preview a click opens.
//!
//! The document is the row's own payload - this head reads no file - so what opens is what the tool
//! returned, rendered by rano's markdown engine in the popup the change and the picture open in.
//! The card only ever shows the first lines; the popup is the whole of it, and neither touches the
//! payload under the card.

use super::*;
use letibot_transcript::TranscriptItem;
use std::cell::RefCell;
use std::collections::BTreeMap;

/// Where a card's rows are, as the draw of its row put them: the lines of that row before the card,
/// and how many the card took. Relative to the row's first line, because the draw knows what it has
/// written and where the row starts is the walk's business - the document card's `Where`, again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Where {
    pub(crate) at: usize,
    pub(crate) lines: usize,
}

/// Every markdown card the last frame drew, by the row it is on, and where. The drawing side holds
/// it through a `&` and records into it, which is why the record is a `RefCell` - the same bargain
/// `ItemCtx::payload_max` makes with a `Cell`.
#[derive(Debug, Default)]
pub(crate) struct Previews {
    pub(crate) drawn: RefCell<BTreeMap<String, Where>>,
}

impl Previews {
    /// Record where a draw put a card. Called by the drawing side, which is handed a `&`.
    pub(crate) fn place(&self, item_id: &str, at: Where) {
        if let Ok(mut drawn) = self.drawn.try_borrow_mut() {
            drawn.insert(item_id.to_string(), at);
        }
    }

    /// Forget the cards whose rows left the transcript - the rule every map keyed by a row's id
    /// keeps (`PdfCards::retain_rows`).
    pub(crate) fn retain_rows(&mut self, held: &std::collections::HashSet<String>) {
        if let Ok(mut drawn) = self.drawn.try_borrow_mut() {
            drawn.retain(|id, _| held.contains(id));
        }
    }
}

impl App {
    /// The rows of the markdown cards on this window, as `(row of the window, the row's item id)`:
    /// the sibling of `picture_rows_in`, read off the same spans, so the row a click lands on is the
    /// row the frame drew the card in.
    pub(crate) fn document_rows_in(&self, start: usize, end: usize) -> Vec<(usize, String)> {
        let end = end.min(self.hist_lines.len());
        let Ok(drawn) = self.preview.drawn.try_borrow() else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for (item_id, w) in drawn.iter() {
            let Some(span) = self.span_for(item_id) else {
                continue;
            };
            for line in span.at + w.at..span.at + w.at + w.lines {
                if line >= start && line < end {
                    out.push((line - start, item_id.clone()));
                }
            }
        }
        out
    }

    /// A click on a markdown card: the document whole, rendered by rano, over the conversation.
    /// The row is left exactly where it is - the popup is an overlay and Esc gives the screen back.
    pub(crate) fn open_preview(&mut self, item_id: &str) {
        let Some(item) = self.items.iter().find(|it| it.item_id == item_id) else {
            return;
        };
        let Some(TranscriptItem::ToolResult {
            payload, call_id, ..
        }) = item.item.as_ref()
        else {
            return;
        };
        let target = self.call_targets.get(call_id).cloned().unwrap_or_default();
        // The name the card's own header found in the display target, not the whole of it: the edge
        // says `notes.md`, and the target may also carry the window the call asked for.
        let path = crate::ui::transcript::markdown_card::of_target(&target)
            .unwrap_or(&target)
            .to_string();
        let body = crate::ui::transcript::markdown_card::body_of(payload);
        if body.is_empty() {
            return;
        }
        // The same reading the card makes: a payload cut inside a fenced block carries that block's
        // own marker as its first line, and the renderer would open a block with it. The line count
        // stays the payload's, so the edge and the card agree on what the tool returned.
        let shown = crate::ui::transcript::markdown_card::render_body(
            &body,
            crate::ui::transcript::markdown_card::starts_at(payload),
        );
        self.open_popup(crate::app::diff_popup::PopupBody::Preview {
            path,
            text: shown.join("\n"),
            lines: body.len(),
        });
    }
}
