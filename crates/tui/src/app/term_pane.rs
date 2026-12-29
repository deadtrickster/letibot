//! The terminal pane's state: the program it shows, what it said last, and the ask it puts
//! to the person. The pane's way out is [`WAY_OUT`].

use super::*;
use letibot_vt::MouseTracking;

/// The way out of a pane: `Ctrl-\` (0x1c), intercepted on the raw stream before anything is
/// forwarded, so the program cannot trap it. One place looks for it, [`App::pane_keys`]; a read
/// the composer consumed has no way out in it, because there the byte is content.
pub const WAY_OUT: u8 = 0x1c;

/// How many rows one wheel notch moves, in the scrollback or as cursor keys to a program on
/// the alternate screen. Three, which is what xterm, VTE and this head's own conversation scroll
/// by - a person's wrist already knows it.
pub(crate) const WHEEL_ROWS: usize = 3;

/// One mouse report the terminal sent, as read off the raw stream. `x` and `y` are the
/// terminal's own, one-based, over the whole window; [`TermPane::route`] is the one place that
/// knows where the pane was drawn and turns them into the pane's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Report {
    /// The button byte, SGR's numbering: `0`–`2` the buttons, `+32` motion, `+64` the wheel, and
    /// the modifier bits `4`/`8`/`16` as the terminal sent them.
    pub(crate) button: u16,
    pub(crate) x: usize,
    pub(crate) y: usize,
    /// SGR's `m`. The X10 form has no release flag of its own - it says *button 3* - and is read
    /// into the same shape.
    pub(crate) release: bool,
}

impl Report {
    fn wheel(&self) -> Option<bool> {
        // 64 is up and 65 down; 66 and 67 are a horizontal wheel, which a pane does not scroll.
        (self.button & 64 != 0 && self.button & 2 == 0).then_some(self.button & 1 == 0)
    }

    fn motion(&self) -> bool {
        self.button & 32 != 0
    }
}

/// What [`report_at`] found at one position of a read.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Scan {
    /// A whole report, ending (exclusive) here.
    Report(Report, usize),
    /// The start of one that the read ended inside.
    Partial,
    /// Not a report.
    No,
}

/// Is there a mouse report at `at`? SGR (`ESC [ < b ; x ; y M|m`) and the legacy X10 form
/// (`ESC [ M` and three bytes, each offset by 32), which a terminal that ignored `?1006` sends.
pub(crate) fn report_at(raw: &[u8], at: usize) -> Scan {
    let rest = &raw[at..];
    // A prefix of a report's introducer that the read ended inside. `ESC` alone is not one: it
    // is the Esc key, which `vi` and `mc` read on purpose, and holding it would deliver a key
    // late. `ESC [` is held, and costs Alt-`[` the same wait.
    if rest == b"\x1b[" {
        return Scan::Partial;
    }
    if let Some(body) = rest.strip_prefix(b"\x1b[<") {
        let Some(len) = body
            .iter()
            .position(|b| !(b.is_ascii_digit() || *b == b';'))
        else {
            // Digits to the end of the read: a report the read cut in half - or, past any
            // plausible length, not a report at all.
            return if body.len() <= 16 {
                Scan::Partial
            } else {
                Scan::No
            };
        };
        if !matches!(body[len], b'M' | b'm') {
            return Scan::No;
        }
        let mut nums = body[..len]
            .split(|b| *b == b';')
            .map(|n| std::str::from_utf8(n).ok()?.parse::<usize>().ok());
        let (Some(Some(b)), Some(Some(x)), Some(Some(y)), None) =
            (nums.next(), nums.next(), nums.next(), nums.next())
        else {
            // Shaped like a report and not one: still the operator's mouse, never the
            // program's text. Swallowed whole, as the old strip did.
            return Scan::Report(
                Report {
                    button: u16::MAX,
                    x: 0,
                    y: 0,
                    release: true,
                },
                at + 3 + len + 1,
            );
        };
        return Scan::Report(
            Report {
                button: b.min(u16::MAX as usize) as u16,
                x,
                y,
                release: body[len] == b'm',
            },
            at + 3 + len + 1,
        );
    }
    if let Some(body) = rest.strip_prefix(b"\x1b[M") {
        if body.len() < 3 {
            return Scan::Partial;
        }
        let b = u16::from(body[0].saturating_sub(32));
        // X10 says *a button was released* as button 3, and says nothing about which.
        let release = b & 3 == 3 && b & 64 == 0 && b & 32 == 0;
        return Scan::Report(
            Report {
                button: b,
                x: usize::from(body[1].saturating_sub(32)),
                y: usize::from(body[2].saturating_sub(32)),
                release,
            },
            at + 6,
        );
    }
    Scan::No
}

/// Is there a focus report at `at` - `ESC [ I` (gained) or `ESC [ O` (lost), xterm's `?1004` pair?
/// Returns where it ends, three bytes on, in the absolute index `report_at` uses: a report in the
/// middle of a read must not cost the read its `ESC [` and keep the letter. A report has no
/// parameters, so `ESC [ 2 I` is a tab and `ESC O A` an application cursor key, and neither is
/// one. A read that ended inside `ESC [` is not held here: [`report_at`] already holds that
/// introducer for the mouse, and the held bytes are scanned again with the next read.
pub(crate) fn focus_at(raw: &[u8], at: usize) -> Option<usize> {
    let rest = &raw[at..];
    (rest.starts_with(b"\x1b[I") || rest.starts_with(b"\x1b[O")).then_some(at + 3)
}

/// What [`visibility_at`] found at one position of a read. (`Surface` is the view the head draws;
/// this is a byte sequence, and both are in `app`.)
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum SurfaceReport {
    /// A whole surface report, ending (exclusive) here.
    At(usize),
    /// The start of one that the read ended inside.
    Partial,
    /// Not a surface report.
    No,
}

/// Is there a mode 2033 surface report at `at` - `ESC [ ? 999 ; 1 n` (potentially visible) or
/// `ESC [ ? 999 ; 2 n` (not), the two `rano::term::visibility::report` reads? The head asks the
/// outer terminal for these, so they land in a read the pane owns exactly as the `?1004` pair does,
/// and only a program that set `?2033` itself may be handed them. Unlike a focus report this one
/// carries parameters, so a read that stopped inside it is [`SurfaceReport::Partial`] and held:
/// typed at a prompt in halves it is `^[[?999;` followed by the report's own bytes.
///
/// Every other private status report - the `ESC [ ? 998 n` a program asks with, the mode-2031
/// theme report, a DECRPM - is not one and goes down as the bytes it was.
pub(crate) fn visibility_at(raw: &[u8], at: usize) -> SurfaceReport {
    let Some(body) = raw[at..].strip_prefix(b"\x1b[?") else {
        return SurfaceReport::No;
    };
    let Some(end) = body.iter().position(|b| !b.is_ascii_digit() && *b != b';') else {
        // Parameters to the end of the read: the report is waiting for its `n` - or it is a
        // program typing at its own terminal, and past `999;1` there is nothing left to become.
        return if body.len() <= 5 {
            SurfaceReport::Partial
        } else {
            SurfaceReport::No
        };
    };
    if body[end] != b'n' || !matches!(&body[..end], b"999;1" | b"999;2") {
        return SurfaceReport::No;
    }
    SurfaceReport::At(at + 3 + end + 1)
}

/// One report, in the encoding the program asked for, at the pane's own coordinates
/// (one-based). `None` when the X10 form cannot carry it - a column or row past 223.
pub(crate) fn encode(r: &Report, sgr: bool, x: usize, y: usize) -> Option<Vec<u8>> {
    if sgr {
        let fin = if r.release { 'm' } else { 'M' };
        return Some(format!("\x1b[<{};{x};{y}{fin}", r.button).into_bytes());
    }
    if x > 223 || y > 223 {
        return None;
    }
    // X10 has no release flag: a release is button 3, the modifiers kept. A button past the one
    // byte it has is dropped rather than wrapped.
    let b = if r.release {
        (r.button & !3) | 3
    } else {
        r.button
    };
    let b = u8::try_from(b).ok().and_then(|b| b.checked_add(32))?;
    Some(vec![0x1b, b'[', b'M', b, 32 + x as u8, 32 + y as u8])
}

/// The pane: a `letibot_vt::Screen` the program's bytes drive, drawn in the conversation's
/// rectangle. [`TermPane::rows`] answers exactly `room` rows, which is what keeps the header,
/// composer and status in place; `ctrl-\` detaches and never ends anything.
pub(crate) struct TermPane {
    /// The program's screen, fed the daemon's bytes and asked for rows.
    pub(crate) screen: letibot_vt::Screen,
    /// The line the operator submitted, verb included - kept for the one sentence this head
    /// says when the pane ends, so *what ended* is not a mystery.
    pub(crate) line: String,
    /// The rectangle last sent to the daemon. A resize is a frame, and a frame per tick
    /// would be a frame per keystroke - this is what makes `TermResize` fire on a change and
    /// not on a redraw.
    pub(crate) sent: (usize, usize),
    /// The operator has left and an ending is on its way: between [`Action::TermClose`] and the
    /// daemon's `TermEnded` a kill is in flight, and a byte written into a pty being signalled is
    /// a byte nobody reads. Not the detach flag, which sends nothing.
    pub(crate) closing: bool,
    /// The operator left with `ctrl-\` and the program is still running. The pane is kept: its
    /// bytes keep arriving and an ending is filed as the row it would have been, which is why
    /// [`App::detach`] drops nothing.
    pub(crate) detached: bool,
    /// How far into the scrollback the operator has wheeled, in rows; `0` is the live screen.
    /// See [`TermPane::route`] for what moves it and what puts it back.
    pub(crate) back: usize,
    /// Where the pane was last drawn, in the terminal's cells (zero-based column and row of
    /// its top-left) - what turns the operator's click into the program's. Recorded by the draw,
    /// because the draw is the one layer that knows; see [`TermPane::route`].
    pub(crate) origin: (usize, usize),
    /// The start of a report - the operator's mouse, or one of the outer terminal's surface
    /// reports - that the read ended inside, kept for the next read rather than forwarded in
    /// halves. See [`report_at`] and [`visibility_at`].
    pub(crate) held: Vec<u8>,
    /// The daemon's number for this pane (protocol 44), `None` between the Enter that put
    /// the rectangle up and the `TermAttached` that names it. Every frame about a pane carries
    /// its number, and this head feeds only the one it holds.
    pub(crate) pane: Option<u32>,
    /// Keys typed before the number arrived, sent in order the moment it does - see
    /// [`App::pane_input`].
    pub(crate) waiting: Vec<u8>,
}

impl TermPane {
    pub(crate) fn new(line: &str, cols: usize, rows: usize) -> TermPane {
        TermPane {
            screen: letibot_vt::Screen::new(rows, cols),
            line: line.to_string(),
            sent: (cols, rows),
            closing: false,
            detached: false,
            back: 0,
            origin: (0, 0),
            held: Vec::new(),
            pane: None,
            waiting: Vec::new(),
        }
    }

    /// The pane's rows for this frame - exactly `room` of them, which is the property the
    /// composer's own row budget depends on. See the type's note.
    pub(crate) fn rows(
        &mut self,
        cols: usize,
        room: usize,
        palette: rano::style::Palette,
    ) -> Vec<String> {
        // Clamped here and not only when wheeled: a resize, `ED 3` or a reset can take history
        // away under a view that was reading it.
        self.back = self.back.min(self.screen.history_len());
        letibot_ui::ansi::pane_rows_back(&mut self.screen, cols, room, palette, self.back)
    }

    /// The pane's share of one read: the bytes the program is sent, with the operator's mouse
    /// decided one report at a time - sent where the program asked for one, cursor keys on the
    /// alternate screen where it did not, and the scrollback on the main screen - and with the
    /// outer terminal's focus and surface reports kept unless the program asked for those too.
    pub(crate) fn route(&mut self, raw: &[u8]) -> Vec<u8> {
        let mut read = std::mem::take(&mut self.held);
        read.extend_from_slice(raw);
        let mut out = Vec::with_capacity(read.len());
        let mut keyed = false;
        let mut at = 0;
        while at < read.len() {
            // The head asked the outer terminal for focus reports (`?1004`, armed by
            // `FocusReporting` in `head.rs`), so they land in every read and would reach a program
            // that never asked as `^[[I` typed at its prompt. Only a program that set the mode
            // itself is sent them. Neither way is a keystroke: a window gaining focus must not
            // snap the operator's scrollback view back to the live screen.
            if let Some(end) = focus_at(&read, at) {
                if self.screen.focus_reporting() {
                    out.extend_from_slice(&read[at..end]);
                }
                at = end;
                continue;
            }
            // The head asks the outer terminal for its surface reports too (mode 2033: Ghostty's
            // occlusion, kitty's), so `ESC [ ? 999 ; Ps n` lands in this read whether or not the
            // program asked, and one that never set `?2033` would read it as typed text. The head
            // has already taken the same read's report as its own news about its window
            // (`App::terminal_reports`); whose the BYTES are is this program's decision.
            match visibility_at(&read, at) {
                SurfaceReport::At(end) => {
                    if self.screen.visibility_reporting() {
                        out.extend_from_slice(&read[at..end]);
                    }
                    at = end;
                    continue;
                }
                SurfaceReport::Partial => {
                    self.held = read[at..].to_vec();
                    break;
                }
                SurfaceReport::No => {}
            }
            match report_at(&read, at) {
                Scan::Report(r, end) => {
                    let sent = self.mouse(&r);
                    keyed |= !sent.is_empty() && self.screen.mouse().tracking != MouseTracking::Off;
                    out.extend_from_slice(&sent);
                    at = end;
                }
                Scan::Partial => {
                    self.held = read[at..].to_vec();
                    break;
                }
                Scan::No => {
                    out.push(read[at]);
                    keyed = true;
                    at += 1;
                }
            }
        }
        if keyed {
            self.back = 0;
        }
        out
    }

    /// One report, decided - see [`TermPane::route`]'s table. Returns the bytes the program is
    /// sent for it, which is none at all in most of the table.
    fn mouse(&mut self, r: &Report) -> Vec<u8> {
        if r.button == u16::MAX {
            return Vec::new();
        }
        let mode = self.screen.mouse();
        let (rows, cols) = self.screen.size();
        // The pane's own coordinates, one-based like the report's: the terminal's column minus
        // the columns left of the pane.
        let x =
            r.x.checked_sub(self.origin.0)
                .filter(|x| (1..=cols).contains(x));
        let y =
            r.y.checked_sub(self.origin.1)
                .filter(|y| (1..=rows).contains(y));
        let (Some(x), Some(y)) = (x, y) else {
            return Vec::new();
        };
        if mode.tracking != MouseTracking::Off {
            let wanted = match (r.wheel(), r.motion()) {
                (Some(_), _) => true,
                (None, false) => true,
                // Motion with a button held is a drag; with none (`b & 3 == 3`) it is a hover.
                (None, true) if r.button & 3 == 3 => mode.tracking == MouseTracking::Motion,
                (None, true) => {
                    matches!(mode.tracking, MouseTracking::Drag | MouseTracking::Motion)
                }
            };
            return if wanted {
                encode(r, mode.sgr, x, y).unwrap_or_default()
            } else {
                Vec::new()
            };
        }
        let Some(up) = r.wheel() else {
            return Vec::new();
        };
        if self.screen.alternate() {
            let key: &[u8] = match (up, self.screen.app_cursor_keys()) {
                (true, false) => b"\x1b[A",
                (false, false) => b"\x1b[B",
                (true, true) => b"\x1bOA",
                (false, true) => b"\x1bOB",
            };
            return key.repeat(WHEEL_ROWS);
        }
        self.back = if up {
            (self.back + WHEEL_ROWS).min(self.screen.history_len())
        } else {
            self.back.saturating_sub(WHEEL_ROWS)
        };
        Vec::new()
    }

    /// The program's bytes, into the screen - and the scrollback view held where the operator
    /// left it: rows pushed past the top while they read are counted into `back`, so the page
    /// stays put rather than sliding under them.
    pub(crate) fn feed(&mut self, bytes: &[u8]) {
        let before = self.screen.scrolled();
        self.screen.feed(bytes);
        if self.back > 0 {
            let grown = (self.screen.scrolled() - before) as usize;
            self.back = self
                .back
                .saturating_add(grown)
                .min(self.screen.history_len());
        }
    }

    /// The last rows the program left on the screen, for the row its ending becomes: what it
    /// printed, not the byte stream behind it. Blank rows are dropped and the tail is kept,
    /// capped at [`PANE_LAST_LINES`], which is what makes an unfolded note safe to draw.
    pub(crate) fn last_rows(&self) -> Vec<String> {
        let (rows, _) = self.screen.size();
        let mut said: Vec<String> = (0..rows)
            .map(|r| self.screen.line(r))
            .map(|l| l.trim_end().to_string())
            .filter(|l| !l.is_empty())
            .collect();
        if said.len() > PANE_LAST_LINES {
            said.drain(..said.len() - PANE_LAST_LINES);
        }
        said
    }

    /// This pane as an OSC 3008 context, when it is one: the type its command opens, and the
    /// daemon's number. `None` while the number has not arrived, once the operator has left with
    /// `ctrl-\` (the program runs, the screen does not have it), and for a command that is not
    /// somewhere else - see [`context_kind`].
    pub(crate) fn context(&self) -> Option<(&'static str, u32)> {
        if self.detached {
            return None;
        }
        Some((context_kind(&self.line)?, self.pane?))
    }
}

impl App {
    /// The context the head should have open on the glass right now - [`TermPane::context`], read
    /// through whichever pane this head holds.
    pub(crate) fn pane_context(&self) -> Option<(&'static str, u32)> {
        self.term.as_ref().and_then(TermPane::context)
    }
}

/// What kind of place a `!term` line opens, in the UAPI.15 words a terminal tints on: `remote`,
/// `vm` or `container`. `None` is no context, and that is the common answer - an editor or a
/// local shell is not somewhere else, and a tint for it would teach the person to ignore the tint.
///
/// The first word decides, and only the first: parsing an `ssh` command line for its host would
/// mean understanding quoting, `-o ProxyCommand`, aliases and `~/.ssh/config`, and `type=` is all a
/// terminal needs to colour a tab.
pub(crate) fn context_kind(line: &str) -> Option<&'static str> {
    let command = match letibot_sessionlog::term_line(line) {
        Some(letibot_sessionlog::TermLine::Run(command)) => command,
        _ => return None,
    };
    let program = command.split_whitespace().next()?.rsplit('/').next()?;
    Some(match program {
        "ssh" | "mosh" | "telnet" => "remote",
        "firecode" => "vm",
        "docker" | "podman" | "machinectl" | "nspawn" | "systemd-nspawn" | "lxc" | "nsenter" => {
            "container"
        }
        _ => return None,
    })
}

/// OSC 3008 `start=` (UAPI.15): the context a terminal follows. `type=` is the field one tints on;
/// `comm=` says who opened it. ST is the `ESC \` the spec recommends over BEL.
pub(crate) fn pane_context_start(id: &str, kind: &str) -> Vec<u8> {
    format!(
        "\x1b]3008;start={};type={kind};comm=letibot-tui\x1b\\",
        context_id_text(id)
    )
    .into_bytes()
}

/// OSC 3008 `end=`: the context is over. It goes out on every way a pane leaves, including the
/// head's own exit - Ghostty keeps the context stack across a reset, so a tint with no `end=`
/// outlives the shell it was opened for.
pub(crate) fn pane_context_end(id: &str) -> Vec<u8> {
    format!("\x1b]3008;end={}\x1b\\", context_id_text(id)).into_bytes()
}

/// An id as UAPI.15 reads one: printable characters, at most 64, `;` and the backslash written as
/// the spec spells them. The ids this head builds are `letibot-<session>-p<pane>` and need none of
/// this; it is the guard for a session id that is not what this build expects.
fn context_id_text(id: &str) -> String {
    // The limit counts the characters the terminal sees, and one escape is four of them: an escape
    // goes in whole or not at all, or the id ends on the bare backslash the escaping prevents.
    const LIMIT: usize = 64;
    let mut out = String::new();
    let mut left = LIMIT;
    for c in id.chars().filter(|&c| c == ' ' || c.is_ascii_graphic()) {
        let (escape, width) = match c {
            '\\' => ("\\x5c", 4),
            ';' => ("\\x3b", 4),
            _ => ("", 1),
        };
        if width > left {
            break;
        }
        left -= width;
        out.push_str(escape);
        if escape.is_empty() {
            out.push(c);
        }
    }
    out
}

/// What this head believes about the session's pane, as a three-state rather than an `Option`:
/// `Unasked` means the question is in flight and a verb must ask, `None` means the daemon said
/// there is no live pane. Reset to `Unasked` on every `Hello`; never derived from anything durable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PaneFact {
    /// Nobody has asked yet: the read is in flight, or this head has not attached.
    Unasked,
    /// The daemon said this session has no live pane.
    None,
    /// The daemon said these are running in it, by number - never empty (protocol 44: a
    /// session may hold several).
    Running(Vec<letibot_sessionlog::PaneBrief>),
}

impl PaneFact {
    /// This fact with one pane added or renamed - what a `TermAttached` tells every head.
    pub(crate) fn with(&self, pane: u32, command: &str) -> PaneFact {
        let mut list = match self {
            PaneFact::Running(list) => list.clone(),
            _ => Vec::new(),
        };
        list.retain(|b| b.pane != pane);
        list.push(letibot_sessionlog::PaneBrief {
            pane,
            command: command.to_string(),
        });
        list.sort_by_key(|b| b.pane);
        PaneFact::Running(list)
    }

    /// This fact with one pane gone - what a `TermEnded` tells every head. A list that
    /// empties is `None`, which is a fact; `Unasked` stays unasked.
    pub(crate) fn without(&self, pane: u32) -> PaneFact {
        match self {
            PaneFact::Running(list) => {
                let rest: Vec<_> = list.iter().filter(|b| b.pane != pane).cloned().collect();
                if rest.is_empty() {
                    PaneFact::None
                } else {
                    PaneFact::Running(rest)
                }
            }
            other => other.clone(),
        }
    }
}

/// The confirmation that ends a pane: it answers the daemon about killing a process tree, never
/// the program about itself. Its yes is `y` and deliberately not Enter, so a stray Enter kills
/// nothing, and anything that is not a deliberate yes cancels.
#[derive(Debug, Clone)]
pub(crate) struct TermAsk {
    /// What is about to end, as a line a person reads - `!term nano notes.txt`, the spelling
    /// the operator typed at the composer when there is one, or `!term <command>` rebuilt from
    /// the daemon's own word when the pane is another head's.
    pub(crate) line: String,
    /// Which pane - the daemon's number, which is what `TermClose` carries. The card names
    /// it beside the line, so a person ending one of several knows which one.
    pub(crate) pane: u32,
}

#[cfg(test)]
mod encode_tests {
    use super::*;

    fn report(button: u16, release: bool) -> Report {
        Report {
            button,
            x: 1,
            y: 1,
            release,
        }
    }

    #[test]
    fn an_x10_button_past_one_byte_is_dropped_and_not_wrapped() {
        for button in [224, 256, 300, u16::MAX] {
            for release in [false, true] {
                assert_eq!(encode(&report(button, release), false, 5, 5), None);
            }
        }
        assert_eq!(
            encode(&report(0, false), false, 5, 6),
            Some(vec![0x1b, b'[', b'M', 32, 37, 38])
        );
        assert_eq!(
            encode(&report(0, true), false, 5, 6),
            Some(vec![0x1b, b'[', b'M', 35, 37, 38])
        );
    }
}

#[cfg(test)]
mod context_tests {
    use super::*;

    #[test]
    fn the_context_type_is_the_commands_first_word() {
        for (line, want) in [
            ("!term ssh dead@lab1x1", "remote"),
            ("!term mosh user@host", "remote"),
            ("!term /usr/bin/ssh host", "remote"),
            ("!term firecode up", "vm"),
            ("!term docker exec -it pg bash", "container"),
            ("!term podman run -it alpine sh", "container"),
            ("!term machinectl shell box", "container"),
            ("!term nsenter -t 1 -m", "container"),
        ] {
            assert_eq!(context_kind(line), Some(want), "{line}");
        }
        // And nothing else is a context: an editor is not somewhere else, and a tint for every
        // pane is a tint nobody reads.
        for line in [
            "!term",
            "!term 2",
            "!term close",
            "!term close 2",
            "!term bash",
            "!term nano notes.txt",
            // Not a hop: a daemon with the same stem, and a wrapper around one.
            "!term sshd",
            "!term sshpass -p x ssh host",
            // Not a pane at all.
            "!ssh dead@host",
        ] {
            assert_eq!(context_kind(line), None, "{line}");
        }
    }

    #[test]
    fn the_context_bytes_are_the_uapi_spelling() {
        assert_eq!(
            String::from_utf8(pane_context_start("letibot-s-42-p1", "remote")).unwrap(),
            "\x1b]3008;start=letibot-s-42-p1;type=remote;comm=letibot-tui\x1b\\"
        );
        assert_eq!(
            String::from_utf8(pane_context_end("letibot-s-42-p1")).unwrap(),
            "\x1b]3008;end=letibot-s-42-p1\x1b\\"
        );
    }

    #[test]
    fn an_id_is_printable_short_and_escaped_the_specs_way() {
        // The two specials are written out, and neither escaping touches the other's backslash.
        assert_eq!(context_id_text("a;b\\cd"), "a\\x3bb\\x5ccd");
        assert_eq!(context_id_text("a\u{0}\u{1b}b"), "ab");
        assert_eq!(context_id_text(&"x".repeat(200)).len(), 64);
        // The 64 counts the characters the terminal sees: an escape that does not fit whole is
        // left out whole, so a cut id never ends on a bare backslash.
        assert_eq!(
            context_id_text(&format!("{};", "x".repeat(60))),
            format!("{}\\x3b", "x".repeat(60))
        );
        assert_eq!(
            context_id_text(&format!("{};rest", "x".repeat(62))),
            "x".repeat(62)
        );
        // The id this head builds passes through whole: the same text opens and closes the context.
        let built = "letibot-s-1798403764321887976-p3";
        assert_eq!(context_id_text(built), built);
    }

    #[test]
    fn a_pane_is_a_context_with_its_number_and_the_screen_on_it() {
        let mut p = TermPane::new("!term ssh dead@lab1x1", 80, 24);
        // No number yet: the `TermAttached` has not arrived, and an id naming no pane is a guess.
        assert_eq!(p.context(), None);
        p.pane = Some(2);
        assert_eq!(p.context(), Some(("remote", 2)));
        // `ctrl-\` leaves the program running and the screen no longer has it: the tint goes.
        p.detached = true;
        assert_eq!(p.context(), None);
        // A local pane is never a context, number or not.
        let mut local = TermPane::new("!term nano notes.txt", 80, 24);
        local.pane = Some(3);
        assert_eq!(local.context(), None);
    }
}
