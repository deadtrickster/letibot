//! OSC 133 semantic prompt marks (FinalTerm): `A` where a prompt starts, `B` where what the
//! person typed starts, `C` where that command's output starts, and `D` where it ended, with
//! its exit code. A screen that reads them jumps prompt to prompt and folds one command's
//! output; tmux 3.7 puts them in copy mode and Ghostty 1.3 moves the cursor with a click.
//!
//! Both of letibot's byte streams — `GET /v1/term`'s pty output and a job's output — already
//! carry whatever the shell inside them prints, so what this module adds is the READING: the
//! web terminal reports a mark's position in the stream so a client can jump to it, and an
//! exec row records the exit code and the runtime the `D` marks describe.
//!
//! Nothing here writes into a shell nobody owns. [`bash_snippet`] is the text for an rc file
//! that wants to emit them, and [`end_mark`] the bytes a shell trailer prints so a line's
//! answer is in the stream even with a bare rc. A stream may therefore carry two `D` marks for
//! one command when a shell integration and the harness both mark it: the row records what the
//! stream says, and a `D` is a fact about the moment it was written.

use std::time::{Duration, SystemTime};

/// The introducer every mark starts with: `OSC 133 ;`.
const OPEN: &[u8] = b"\x1b]133;";

/// The longest run of bytes one mark may hold before it is called what it looks like: output.
/// A mark is a handful of bytes, and a stray introducer whose terminator never comes must not
/// hold back the stream behind it for the rest of the session.
pub const MAX_MARK: usize = 256;

/// Which of the four a mark is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mark {
    /// `A`: a prompt starts here.
    Prompt,
    /// `B`: what the person typed starts here.
    Input,
    /// `C`: that command's output starts here.
    Output,
    /// `D`: the command ended, and its exit code may be with it.
    End,
}

impl Mark {
    /// The one-letter word a mark is spelled with, on the wire and in the shell.
    pub fn code(self) -> &'static str {
        match self {
            Mark::Prompt => "A",
            Mark::Input => "B",
            Mark::Output => "C",
            Mark::End => "D",
        }
    }

    /// The four, in the order a prompt writes them.
    pub const ALL: [Mark; 4] = [Mark::Prompt, Mark::Input, Mark::Output, Mark::End];
}

impl std::str::FromStr for Mark {
    type Err = ();

    /// The four capitals the scheme defines, and nothing else: a lowercase `a` is a program's
    /// own output, and reading it as a prompt would move a cursor nobody meant to move.
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "A" => Ok(Mark::Prompt),
            "B" => Ok(Mark::Input),
            "C" => Ok(Mark::Output),
            "D" => Ok(Mark::End),
            _ => Err(()),
        }
    }
}

/// One mark and where it was.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Located {
    pub mark: Mark,
    /// Byte offset of the mark's introducer in the whole stream the scanner was fed, counting
    /// every byte pushed since it was made. A client that has received `n` output bytes knows
    /// where a mark is: it is in what it already has when `at < n`.
    pub at: u64,
    /// The exit code a `D` carried — `133;D;1`, or `133;D;exit=1` as Ghostty and friends spell
    /// it. `None` for the other three, and for a `D` whose shell said nothing.
    pub exit: Option<i32>,
}

/// Reads marks out of a byte stream as it arrives. The bytes are not consumed by the scan: a
/// mark is a sequence a terminal is meant to see, so every caller forwards exactly what it read
/// and hands this scanner a copy.
#[derive(Debug, Default)]
pub struct Scanner {
    /// Bytes classified since the start, so a mark can be named by position.
    read: u64,
    /// Only what could still grow into a mark is held; everything else is classified at once.
    held: Vec<u8>,
}

impl Scanner {
    pub fn new() -> Scanner {
        Scanner::default()
    }

    /// The marks that became whole in these bytes, in order.
    pub fn push(&mut self, bytes: &[u8]) -> Vec<Located> {
        self.held.extend_from_slice(bytes);
        let mut found = Vec::new();
        loop {
            let open = match find(&self.held, OPEN) {
                Some(at) => at,
                None => {
                    // Nothing here starts a mark. Keep only a tail that could still grow into
                    // an introducer — the stream may have been cut in the middle of one.
                    let keep = carry(&self.held);
                    self.consume(self.held.len() - keep);
                    return found;
                }
            };
            if open > 0 {
                self.consume(open);
            }
            // `held` now begins with an introducer.
            let Some(end) = terminator(&self.held) else {
                if self.held.len() > OPEN.len() + MAX_MARK {
                    // No terminator within the window a mark may take: this introducer was
                    // output, and the scan goes on after it.
                    self.consume(OPEN.len());
                    continue;
                }
                return found;
            };
            if let Some((mark, exit)) = body(&self.held[OPEN.len()..end.at]) {
                found.push(Located {
                    mark,
                    at: self.read,
                    exit,
                });
            }
            self.consume(end.at + end.len);
        }
    }

    /// The stream is over: what is held can grow into nothing more, and the count says so.
    pub fn finish(&mut self) {
        self.consume(self.held.len());
    }

    /// Bytes of the stream classified so far: what a caller that counts its own output can
    /// compare [`Located::at`] against.
    pub fn read(&self) -> u64 {
        self.read
    }

    fn consume(&mut self, n: usize) {
        self.read += n as u64;
        self.held.drain(..n);
    }
}

/// Where a sequence's terminator sits, and how many bytes it is: BEL, or ST (`ESC \`).
struct Terminator {
    at: usize,
    len: usize,
}

fn terminator(held: &[u8]) -> Option<Terminator> {
    let from = OPEN.len();
    let window = held.len().min(from + MAX_MARK);
    let mut i = from;
    while i < window {
        match held[i] {
            0x07 => return Some(Terminator { at: i, len: 1 }),
            0x1b if i + 1 < window && held[i + 1] == b'\\' => {
                return Some(Terminator { at: i, len: 2 });
            }
            _ => i += 1,
        }
    }
    None
}

/// What a mark's body says: which mark, and the exit code a `D` carried. `None` for anything
/// that is not one of the four — a private `133;P;…`, a body cut by another escape — is output,
/// not a mark, and it stays in the stream unread.
fn body(text: &[u8]) -> Option<(Mark, Option<i32>)> {
    let text = std::str::from_utf8(text).ok()?;
    let mut parts = text.split(';');
    let mark = parts.next()?.parse::<Mark>().ok()?;
    let exit = if mark == Mark::End {
        parts.find_map(|p| match p.trim().strip_prefix("exit=") {
            Some(v) => v.parse::<i32>().ok(),
            None => p.trim().parse::<i32>().ok(),
        })
    } else {
        None
    };
    Some((mark, exit))
}

/// The longest suffix of `held` that is a proper prefix of the introducer: the bytes that must
/// wait for the next read because they could still become a mark.
fn carry(held: &[u8]) -> usize {
    (1..OPEN.len())
        .rev()
        .find(|&k| held.ends_with(&OPEN[..k]))
        .unwrap_or(0)
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    // `windows` panics on a window larger than the slice, and a first read of three bytes is
    // an ordinary thing for a pty to hand a reader.
    if hay.len() < needle.len() {
        return None;
    }
    hay.windows(needle.len()).position(|w| w == needle)
}

/// The `D` mark for a status, as a shell trailer prints it — BEL-terminated, the short
/// spelling every terminal accepts. For a stream a screen reads, and only there: an escape in
/// a pipe the model reads is noise, not a mark.
pub fn end_mark(status: i32) -> String {
    format!("\x1b]133;D;{status}\x07")
}

/// The lines for a bash rc file that wants to emit the marks. Source them at the END of the
/// rc: `PS1` is wrapped, not replaced, and the prompt written for a shell that had none is
/// bash's own default rather than an empty one.
///
/// The order per line is `A` `B` `C` output `D`. `A` and `B` bracket the prompt inside
/// `\[ … \]` so readline still counts its width; `C` is `PS0`, printed after the line is read
/// and before it runs, and is NOT bracketed because PS0 never reaches readline; `D` comes from
/// `PROMPT_COMMAND`, where `$?` is still the status of the line that just finished.
pub fn bash_snippet() -> &'static str {
    r#"# OSC 133 semantic marks (FinalTerm): A prompt, B input, C output, D end with $?.
__lt_133_precmd() { printf '\033]133;D;%s\007' "$?"; }
case ";${PROMPT_COMMAND};" in
    *";__lt_133_precmd;"*) ;;
    *) PROMPT_COMMAND="__lt_133_precmd${PROMPT_COMMAND:+;$PROMPT_COMMAND}" ;;
esac
PS1='\[\033]133;A\007\]'"${PS1:-\u@\h:\w\$ }"'\[\033]133;B\007\]'
PS0='\033]133;C\007'
"#
}

/// One command as its marks describe it: the answer it gave, and how long its output was open.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Command {
    /// The exit code its `D` carried, when the shell said one.
    pub exit: Option<i32>,
    /// From the mark that opened the command's output (`C`, or the `B` before it when no `C`
    /// came) to its `D`. `None` for a `D` with neither before it: an ending with no measured
    /// start is still an ending, and a duration invented from the stream's start is not one.
    pub ran: Option<Duration>,
    /// Where its `D` mark sat in the stream.
    pub at: u64,
}

/// The marks of one stream, paired into commands as they close. Where [`Scanner`] is a pure
/// reader, this one is stamped by the caller: a mark's duration is the gap between two reads,
/// which only the reader of a live stream knows.
#[derive(Debug, Default)]
pub struct Tracker {
    scanner: Scanner,
    /// When the command now running opened its output, if a mark said so.
    open: Option<SystemTime>,
    commands: Vec<Command>,
}

impl Tracker {
    pub fn new() -> Tracker {
        Tracker::default()
    }

    /// Feed the next bytes and when they arrived. The marks they completed come back as well as
    /// being recorded, so a reader that wants positions and a reader that wants answers are one
    /// scan and not two.
    pub fn push(&mut self, bytes: &[u8], at: SystemTime) -> Vec<Located> {
        let found = self.scanner.push(bytes);
        for m in found.iter() {
            match m.mark {
                Mark::Output => self.open = Some(at),
                Mark::Input => {
                    // A `B` opens a command too, for a shell that marks its input and not its
                    // output; a `C` that comes later is the better start and replaces it.
                    if self.open.is_none() {
                        self.open = Some(at);
                    }
                }
                // A prompt between two `D`s says whatever was open is not the next command.
                Mark::Prompt => self.open = None,
                Mark::End => {
                    let ran = self
                        .open
                        .map(|started| at.duration_since(started).unwrap_or_default());
                    self.commands.push(Command {
                        exit: m.exit,
                        ran,
                        at: m.at,
                    });
                    self.open = None;
                }
            }
        }
        found
    }

    /// The commands the stream has closed, oldest first.
    pub fn commands(&self) -> &[Command] {
        &self.commands
    }

    /// The stream is over; nothing else can close.
    pub fn finish(&mut self) {
        self.scanner.finish();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A mark spelled the two ways terminals accept: BEL, and ST.
    fn bel(body: &str) -> Vec<u8> {
        format!("\x1b]133;{body}\x07").into_bytes()
    }

    fn st(body: &str) -> Vec<u8> {
        format!("\x1b]133;{body}\x1b\\").into_bytes()
    }

    #[test]
    fn the_four_marks_read_back_from_their_letters() {
        for m in Mark::ALL {
            assert_eq!(m.code().parse::<Mark>().unwrap(), m);
        }
        // Lowercase is a program's output, not a prompt.
        assert!("a".parse::<Mark>().is_err());
        assert!("E".parse::<Mark>().is_err());
    }

    #[test]
    fn a_whole_stream_of_marks_reads_in_order_with_its_offsets() {
        let mut stream = b"prompt $ ".to_vec();
        stream.extend(bel("A"));
        stream.extend_from_slice(b"xterm $ ");
        stream.extend(bel("B"));
        stream.extend(bel("C"));
        stream.extend_from_slice(b"one\n");
        stream.extend(bel("D;0"));
        let mut s = Scanner::new();
        let at: Vec<(Mark, u64, Option<i32>)> = s
            .push(&stream)
            .iter()
            .map(|l| (l.mark, l.at, l.exit))
            .collect();
        // `prompt $ ` is 9 bytes, a BEL mark 8, `xterm $ ` 8, `one\n` 4.
        assert_eq!(
            at,
            vec![
                (Mark::Prompt, 9, None),
                (Mark::Input, 25, None),
                (Mark::Output, 33, None),
                (Mark::End, 45, Some(0)),
            ]
        );
        assert_eq!(s.read(), stream.len() as u64);
    }

    #[test]
    fn a_mark_split_across_two_reads_is_still_one_mark() {
        let bytes = bel("D;7");
        // Cut at every point: no half may read as a mark, and the second half must complete it.
        for cut in 1..bytes.len() {
            let mut s = Scanner::new();
            assert!(
                s.push(&bytes[..cut]).is_empty(),
                "a half mark cut at {cut} was read as one"
            );
            assert_eq!(
                s.push(&bytes[cut..]),
                vec![Located {
                    mark: Mark::End,
                    at: 0,
                    exit: Some(7)
                }],
                "cut at {cut}"
            );
            assert_eq!(s.read(), bytes.len() as u64, "cut at {cut}");
        }
    }

    #[test]
    fn the_terminator_is_bel_or_st_and_the_body_may_carry_params() {
        let mut s = Scanner::new();
        assert_eq!(
            s.push(&st("C")),
            vec![Located {
                mark: Mark::Output,
                at: 0,
                exit: None
            }]
        );
        // The FinalTerm spelling is a bare number; Ghostty and friends spell it `exit=`.
        for (body, want) in [("D;2", Some(2)), ("D;exit=130", Some(130)), ("D;", None)] {
            let mut s = Scanner::new();
            assert_eq!(s.push(&bel(body))[0].exit, want, "{body}");
        }
        // A code that is not the first param, and an empty param before it.
        let mut s = Scanner::new();
        assert_eq!(s.push(&bel("D;cmd=ls;exit=3"))[0].exit, Some(3));
        let mut s = Scanner::new();
        assert_eq!(s.push(&bel("D;;0"))[0].exit, Some(0));
    }

    #[test]
    fn what_is_not_a_mark_is_left_alone() {
        let mut s = Scanner::new();
        // A private 133 body, a lowercase letter, and the neighbouring OSC 1337 the exec
        // trailer uses: none of them a mark, all of them counted as bytes read.
        let private = bel("P;private");
        let lower = bel("a");
        let trailer = b"\x1b]1337;letibot;m;0;/w\x07";
        assert!(s.push(&private).is_empty());
        assert!(s.push(&lower).is_empty());
        assert!(s.push(trailer).is_empty());
        assert_eq!(
            s.read(),
            (private.len() + lower.len() + trailer.len()) as u64
        );
    }

    #[test]
    fn an_introducer_that_never_terminates_is_output_and_the_scan_goes_on() {
        let mut stream = b"\x1b]133;".to_vec();
        stream.extend(std::iter::repeat_n(b'a', MAX_MARK * 2));
        stream.extend(bel("A"));
        let mut s = Scanner::new();
        let found = s.push(&stream);
        assert_eq!(
            found,
            vec![Located {
                mark: Mark::Prompt,
                at: OPEN.len() as u64 + (MAX_MARK * 2) as u64,
                exit: None,
            }],
            "the mark after the run of ordinary bytes is still found, at its place"
        );
        assert_eq!(s.read(), stream.len() as u64);
    }

    #[test]
    fn a_mark_inside_the_bytes_a_command_printed_is_a_mark_like_any_other() {
        // A viewer cannot tell a shell's mark from one `cat` printed, and does not need to:
        // the position is where a screen would have jumped.
        let mut s = Scanner::new();
        s.push(b"cat said ");
        let found = s.push(&bel("D;0"));
        assert_eq!(found[0].at, 9);
    }

    /// Two lines of a real interactive bash with [`bash_snippet`] sourced, recorded from a pty
    /// (`echo one`, then `false`) and kept byte for byte, readline's bracketed-paste modes and
    /// the prompt text included: the offsets a client jumps on are measured over exactly these
    /// bytes, so nothing here is tidied.
    const RECORDED: &str = concat!(
        "echo one\r\n\u{1b}[?2004l\r\u{1b}]133;C\u{7}one\r\n\u{1b}]133;D;0\u{7}",
        "\u{1b}[?2004h\u{1b}]133;A\u{7}lt$ \u{1b}]133;B\u{7}",
        "false\r\n\u{1b}[?2004l\r\u{1b}]133;C\u{7}\u{1b}]133;D;1\u{7}",
        "\u{1b}[?2004h\u{1b}]133;A\u{7}lt$ \u{1b}]133;B\u{7}",
    );

    #[test]
    fn a_recorded_shell_stream_reads_as_its_marks_in_order() {
        let bytes = RECORDED.as_bytes();
        let mut s = Scanner::new();
        let found = s.push(bytes);
        let marks: Vec<(&str, Option<i32>)> =
            found.iter().map(|l| (l.mark.code(), l.exit)).collect();
        assert_eq!(
            marks,
            vec![
                ("C", None),
                ("D", Some(0)),
                ("A", None),
                ("B", None),
                ("C", None),
                ("D", Some(1)),
                ("A", None),
                ("B", None),
            ]
        );
        // The positions are the introducers' own, measured over the recorded bytes.
        assert_eq!(found[0].at, RECORDED.find("\u{1b}]133;C").unwrap() as u64);
        assert_eq!(found[5].at, RECORDED.find("\u{1b}]133;D;1").unwrap() as u64);
        assert_eq!(s.read(), bytes.len() as u64);
    }

    /// The same bytes arriving one at a time — the worst cut a pty can hand a reader — read as
    /// the same stream at the same places.
    #[test]
    fn the_recorded_stream_reads_the_same_one_byte_at_a_time() {
        let bytes = RECORDED.as_bytes();
        let mut one_at_a_time = Vec::new();
        let mut slow = Scanner::new();
        for b in bytes {
            one_at_a_time.extend(slow.push(&[*b]));
        }
        slow.finish();
        let mut whole = Scanner::new();
        let want = whole.push(bytes);
        assert_eq!(one_at_a_time, want);
        assert_eq!(slow.read(), whole.read());
    }

    #[test]
    fn a_tracker_pairs_the_output_mark_with_the_end_it_closes() {
        let t0 = SystemTime::now();
        let at = |secs: u64| t0 + Duration::from_secs(secs);
        let mut t = Tracker::new();
        t.push(b"\x1b]133;A\x07$ ", at(0));
        t.push(b"\x1b]133;B\x07", at(1));
        t.push(b"\x1b]133;C\x07", at(2));
        t.push(b"working\n", at(3));
        t.push(b"\x1b]133;D;0\x07", at(5));
        // The second command's shell marked the input and never got to its output.
        t.push(b"\x1b]133;A\x07$ \x1b]133;B\x07", at(6));
        t.push(b"\x1b]133;D;2\x07", at(9));
        // A third with nothing before it: an answer, and no measured start.
        t.push(b"\x1b]133;D;3\x07", at(10));
        let cmds = t.commands();
        assert_eq!(cmds.len(), 3);
        assert_eq!(cmds[0].exit, Some(0));
        assert_eq!(cmds[0].ran, Some(Duration::from_secs(3)));
        assert_eq!(cmds[0].at, 34);
        assert_eq!(cmds[1].exit, Some(2));
        assert_eq!(cmds[1].ran, Some(Duration::from_secs(3)), "from the B");
        assert_eq!(cmds[2].exit, Some(3));
        assert_eq!(cmds[2].ran, None, "no opening mark, no duration");
        assert_eq!(cmds[2].at, 72);
    }

    #[test]
    fn a_prompt_between_two_ends_closes_nothing_and_clears_the_start() {
        let t0 = SystemTime::now();
        let mut t = Tracker::new();
        t.push(b"\x1b]133;B\x07", t0);
        // The person typed at a prompt and the shell redrew it: no command ran in between.
        t.push(b"\x1b]133;A\x07$ ", t0 + Duration::from_secs(1));
        assert!(t.commands().is_empty());
        t.push(b"\x1b]133;D;0\x07", t0 + Duration::from_secs(2));
        assert_eq!(t.commands()[0].ran, None);
    }

    #[test]
    fn the_end_mark_is_the_bytes_the_scanner_reads() {
        let bytes = end_mark(127).into_bytes();
        let mut s = Scanner::new();
        assert_eq!(
            s.push(&bytes),
            vec![Located {
                mark: Mark::End,
                at: 0,
                exit: Some(127)
            }]
        );
    }

    /// The snippet is seven lines and every mark letter it must write is in it. That it EMITS
    /// them is proved by a real bash at `shell::tests`, and by [`RECORDED`].
    #[test]
    fn the_snippet_writes_all_four_marks_and_keeps_the_prompt_it_was_given() {
        let s = bash_snippet();
        for body in ["133;A", "133;B", "133;C", "133;D;%s"] {
            assert!(s.contains(body), "{body} is not in the snippet:\n{s}");
        }
        // Wrapped, not replaced: an rc that sets its own prompt keeps it.
        assert!(s.contains("\"${PS1:-"), "the prompt is replaced:\n{s}");
        // And sourcing it twice does not stack a second `D` on every prompt.
        assert!(
            s.contains("*\";__lt_133_precmd;\"*)"),
            "not idempotent:\n{s}"
        );
    }
}
