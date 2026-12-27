//! The ANSI → HTML half of the contact sheets.
//!
//! The pane-screenshot pipeline is `capture-pane -e` → `aha --black` → headless Chrome. A test has
//! no pane to capture and this box has no `aha`, and the frames arrive as the rows the head
//! composed with the SGR state it wrote — so the conversion lives here, in the same crate that
//! wrote the escapes, and the only thing the shell needs is a browser.
//!
//! The mapping is the terminal's, not a theme's: the head's palette is 16-colour SGR plus the two
//! 256-colour backgrounds the diff roles use, so the table below is what a terminal would show,
//! with the faint attribute rendered as opacity and reverse video as a swap.

/// The column pitch, in the pixels the screenshot is sized with. 13px DejaVu Sans Mono advances
/// 7.8px; the sheet rounds up so nothing at the right edge is cut by a fraction.
const COL_PX: usize = 8;
/// The row pitch. `line-height` in the CSS below is the same number, so the frame on the glass is
/// the frame the size was computed for.
const ROW_PX: usize = 16;
/// The padding inside a frame, and the height of the label above a block on a contact sheet.
const PAD: usize = 14;
const LABEL_PX: usize = 22;

/// HTML-escape a run of text. Control bytes are already gone: the head's own frames carry none,
/// and the sequence parser below drops anything it does not understand.
pub(super) fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 8);
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(c),
        }
    }
    out
}

/// The sheet's stylesheet: a dark terminal, one monospace pitch, no wrapping. A wrapped line in a
/// contact sheet is the very defect the gate looks for, so `white-space: pre` is the point. The
/// CJK and emoji families are there so the unicode surface's rows land on a glyph rather than on
/// a box — a missing font would look like a rendering defect and is not one.
const CSS: &str = "body{margin:0;padding:12px;background:#0a0a0a;color:#d8d8d8;\
font:13px/16px 'DejaVu Sans Mono','Noto Sans Mono CJK SC','Noto Color Emoji',monospace}\
pre{margin:0;white-space:pre;overflow:visible}\
.frame{background:#101010;padding:6px;margin:0 0 14px 0;border:1px solid #2a2a2a}\
.label{color:#8a8a8a;margin:0 0 3px 0}\
h2{color:#8a8a8a;font-weight:normal;margin:6px 0}\
a{color:inherit;text-decoration:underline}";

/// A document of the given pixel size, so `scripts/tui-reflow-png.sh` sizes Chrome's window from
/// the file itself rather than guessing the font metrics.
pub(super) fn document_with(body: &str, w_px: usize, h_px: usize) -> String {
    format!(
        "<!doctype html><html><head><meta charset=\"utf-8\">\
         <meta name=\"letibot-shot\" content=\"{w_px}x{h_px}\">\
         <style>{CSS}</style></head><body>{body}</body></html>\n"
    )
}

/// One frame as a `<pre>` block, with the SGR of the head's palette turned into inline styles.
pub(super) fn block(rows: &[String], label: &str) -> String {
    let mut out = String::from("<div class=\"frame\">");
    if !label.is_empty() {
        out.push_str(&format!("<div class=\"label\">{}</div>", escape(label)));
    }
    out.push_str("<pre>");
    for (i, r) in rows.iter().enumerate() {
        if i > 0 {
            out.push('\n');
        }
        out.push_str(&styled(r));
    }
    out.push_str("</pre></div>");
    out
}

/// One frame as a page of its own, sized to the terminal it was drawn for.
pub(super) fn page(rows: &[String], w: usize, h: usize) -> String {
    document_with(&block(rows, ""), w * COL_PX + 2 * PAD, h * ROW_PX + 2 * PAD)
}

/// The contact sheet's size: every block stacked, each with its label and its padding.
pub(super) fn sheet_size(sizes: &[(usize, usize)]) -> (usize, usize) {
    let widest = sizes.iter().map(|(w, _)| *w).max().unwrap_or(80);
    let rows: usize = sizes.iter().map(|(_, h)| h).sum();
    let blocks = sizes.len().max(1);
    (
        widest * COL_PX + 2 * PAD + 4,
        rows * ROW_PX + blocks * (LABEL_PX + 2 * PAD + 9) + 2 * PAD,
    )
}

/// The SGR state a row is drawn in. Only what the head's palette emits is modelled, plus the
/// 256-colour and truecolour forms a layer could ask for.
#[derive(Default, Clone, PartialEq, Eq)]
struct Sgr {
    fg: Option<String>,
    bg: Option<String>,
    /// The same colour's bright form, kept apart because bold can arrive before or after the
    /// colour in one parameter list and the resolution is the terminal's: bold is the bright cell.
    fg_bold: Option<String>,
    bg_bold: Option<String>,
    bold: bool,
    faint: bool,
    italic: bool,
    underline: bool,
    reverse: bool,
}

impl Sgr {
    fn css(&self) -> String {
        let mut out = String::new();
        let (fg, bg) = if self.bold {
            (
                self.fg_bold.clone().or_else(|| self.fg.clone()),
                self.bg_bold.clone().or_else(|| self.bg.clone()),
            )
        } else {
            (self.fg.clone(), self.bg.clone())
        };
        let (fg, bg) = if self.reverse {
            (
                fg.or_else(|| Some("#d8d8d8".into())),
                bg.or_else(|| Some("#101010".into())),
            )
        } else {
            (fg, bg)
        };
        if let Some(c) = fg {
            out.push_str(&format!("color:{c};"));
        }
        if let Some(c) = bg {
            out.push_str(&format!("background:{c};"));
        }
        if self.bold {
            out.push_str("font-weight:bold;");
        }
        if self.faint {
            out.push_str("opacity:.62;");
        }
        if self.italic {
            out.push_str("font-style:italic;");
        }
        if self.underline {
            out.push_str("text-decoration:underline;");
        }
        out
    }
}

/// Write the buffered text, opening a span only when the style changed since the last run.
fn flush(st: &Sgr, text: &mut String, open: &mut Option<String>, out: &mut String) {
    if text.is_empty() {
        return;
    }
    let css = st.css();
    if open.as_ref() != Some(&css) {
        if open.is_some() {
            out.push_str("</span>");
        }
        if !css.is_empty() {
            out.push_str(&format!("<span style=\"{css}\">"));
        }
        *open = (!css.is_empty()).then_some(css);
    }
    out.push_str(&escape(text));
    text.clear();
}

/// One row to HTML: the text between the escape sequences, each run carrying the style in force.
fn styled(row: &str) -> String {
    let mut out = String::with_capacity(row.len() + 32);
    let mut st = Sgr::default();
    let mut open: Option<String> = None;
    let mut linked = false;
    let mut text = String::new();
    let mut chars = row.chars().peekable();

    while let Some(c) = chars.next() {
        if c != '\x1b' {
            text.push(c);
            continue;
        }
        flush(&st, &mut text, &mut open, &mut out);
        match chars.peek().copied() {
            Some('[') => {
                chars.next();
                let mut params = String::new();
                for d in chars.by_ref() {
                    if ('@'..='~').contains(&d) {
                        if d == 'm' {
                            apply(&mut st, &params);
                        }
                        break;
                    }
                    params.push(d);
                }
            }
            Some(']') => {
                chars.next();
                let mut osc = String::new();
                for d in chars.by_ref() {
                    if d == '\u{7}' {
                        break;
                    }
                    if d == '\x1b' {
                        // ST: the next byte is `\`.
                        chars.next();
                        break;
                    }
                    osc.push(d);
                }
                // OSC 8 is a link: `8;;URL` opens one, `8;;` with an empty URL closes it.
                if let Some(rest) = osc.strip_prefix("8;;") {
                    if open.take().is_some() {
                        out.push_str("</span>");
                    }
                    if std::mem::take(&mut linked) {
                        out.push_str("</a>");
                    }
                    if !rest.is_empty() && rest != "none" {
                        out.push_str(&format!(
                            "<a href=\"{}\">",
                            escape(&rest.replace('"', "&quot;"))
                        ));
                        linked = true;
                    }
                }
            }
            // Any other sequence is not this head's; skip the introducer and carry on.
            _ => {
                chars.next();
            }
        }
    }
    flush(&st, &mut text, &mut open, &mut out);
    if open.is_some() {
        out.push_str("</span>");
    }
    out
}

/// Apply one SGR parameter list to the state.
fn apply(st: &mut Sgr, params: &str) {
    let p: Vec<u16> = if params.is_empty() {
        vec![0]
    } else {
        params.split(';').map(|s| s.parse().unwrap_or(0)).collect()
    };
    let mut i = 0;
    while i < p.len() {
        match p[i] {
            0 => *st = Sgr::default(),
            1 => st.bold = true,
            2 => st.faint = true,
            3 => st.italic = true,
            4 => st.underline = true,
            7 => st.reverse = true,
            22 => {
                st.bold = false;
                st.faint = false;
            }
            23 => st.italic = false,
            24 => st.underline = false,
            27 => st.reverse = false,
            n @ 30..=37 => {
                st.fg = Some(BASIC[(n - 30) as usize].to_string());
                st.fg_bold = Some(BRIGHT[(n - 30) as usize].to_string());
            }
            39 => {
                st.fg = None;
                st.fg_bold = None;
            }
            n @ 40..=47 => {
                st.bg = Some(BASIC[(n - 40) as usize].to_string());
                st.bg_bold = Some(BRIGHT[(n - 40) as usize].to_string());
            }
            49 => {
                st.bg = None;
                st.bg_bold = None;
            }
            n @ 90..=97 => {
                st.fg = Some(BRIGHT[(n - 90) as usize].to_string());
                st.fg_bold = st.fg.clone();
            }
            n @ 100..=107 => {
                st.bg = Some(BRIGHT[(n - 100) as usize].to_string());
                st.bg_bold = st.bg.clone();
            }
            c @ (38 | 48) => {
                let colour = match p.get(i + 1) {
                    Some(5) => p.get(i + 2).map(|n| xterm256(*n)),
                    Some(2) => match (p.get(i + 2), p.get(i + 3), p.get(i + 4)) {
                        (Some(r), Some(g), Some(b)) => Some(format!("#{r:02x}{g:02x}{b:02x}")),
                        _ => None,
                    },
                    _ => None,
                };
                match colour {
                    Some(col) if c == 38 => {
                        st.fg = Some(col.clone());
                        st.fg_bold = Some(col);
                    }
                    Some(col) => {
                        st.bg = Some(col.clone());
                        st.bg_bold = Some(col);
                    }
                    None => {}
                }
                i += 2;
            }
            _ => {}
        }
        i += 1;
    }
}

const BASIC: [&str; 8] = [
    "#000000", "#cc5555", "#55cc55", "#cccc55", "#5555cc", "#cc55cc", "#55cccc", "#cccccc",
];
const BRIGHT: [&str; 8] = [
    "#666666", "#ff5555", "#55ff55", "#ffff55", "#5555ff", "#ff55ff", "#55ffff", "#ffffff",
];

/// The xterm 256-colour cube, computed rather than tabulated: the head uses two of its cells
/// (`48;5;22` and `48;5;52`, the diff's added and removed backgrounds).
fn xterm256(n: u16) -> String {
    if n < 8 {
        return BASIC[n as usize].to_string();
    }
    if n < 16 {
        return BRIGHT[n as usize - 8].to_string();
    }
    if n < 232 {
        let v = [0u8, 95, 135, 175, 215, 255];
        let k = n - 16;
        let (r, g, b) = (
            v[(k / 36) as usize],
            v[(k % 36 / 6) as usize],
            v[(k % 6) as usize],
        );
        return format!("#{r:02x}{g:02x}{b:02x}");
    }
    let g = 8 + (n - 232) * 10;
    format!("#{g:02x}{g:02x}{g:02x}")
}

/// The converter's own guarantees: the styles the head's palette emits land, a reset returns to
/// the default, and the text survives — so a sheet that looks wrong is the head's drawing and not
/// this file's.
#[test]
fn the_converter_keeps_the_columns_and_the_colours() {
    let row = "\u{1b}[1;31mFAILED\u{1b}[0m plain \u{1b}[48;5;22madded\u{1b}[0m";
    let html = styled(row);
    assert!(html.contains("color:#ff5555"), "bold red: {html}");
    assert!(
        html.contains("background:#005f00"),
        "the added cell: {html}"
    );
    assert!(html.contains("FAILED") && html.contains("plain") && html.contains("added"));
    // The tags carry no text of their own: stripping them gives the row's own text back, which is
    // what the sheet's size is measured on. Split on both brackets, so a piece is either a tag's
    // attributes or text and never a text run glued to the tag that closed it.
    let back = html
        .split(['<', '>'])
        .filter(|s| {
            !(s.starts_with("span")
                || s.starts_with("/span")
                || s.starts_with("a ")
                || s.starts_with("/a"))
        })
        .collect::<String>();
    assert_eq!(back, "FAILED plain added");
}

/// A link ends where the row ends it, so what is after one is not drawn as part of it.
#[test]
fn the_converter_closes_a_link() {
    let html = styled("a \u{1b}]8;;https://x.example\u{1b}\\b\u{1b}]8;;\u{1b}\\ c");
    assert_eq!(html, "a <a href=\"https://x.example\">b</a> c");
}
