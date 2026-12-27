//! The Program Status Protocol (OSC 7501): a program tells its terminal what it is doing - at rest,
//! working, blocked on the user, finished, failed - and why, in the byte stream itself. Claude Code,
//! Codex, Copilot and others speak it, and only once the terminal has answered the protocol's `?`
//! probe. Spec: https://www.superlogical.com/rex/docs/build/program-status
//!
//! Two pure halves: a [`Scanner`] finds the sequences in any byte stream and disturbs nothing, so
//! whoever owns a pty feeds it what the program wrote; [`Records`] is the set of records one terminal
//! holds. [`query_reply`] is the only thing a terminal ever writes back, and [`Record::line`] is the
//! one wording the tree gives a record.

/// The introducer of every sequence: `ESC ] 7501 ;`.
pub const INTRO: &[u8] = b"\x1b]7501;";
/// A new shell prompt (`OSC 133 ; A`): the program is over, so its working and blocked records go.
pub const PROMPT_START: &[u8] = b"\x1b]133;A";
/// RIS: every record goes.
pub const FULL_RESET: &[u8] = b"\x1bc";
const MARKERS: [&[u8]; 3] = [INTRO, PROMPT_START, FULL_RESET];

/// The spec's caps. A report over any of them is discarded whole, so a hostile program cannot make
/// a terminal store or work without bound.
pub const MAX_SEQUENCE: usize = 4096;
pub const MAX_BODY: usize = MAX_SEQUENCE - INTRO.len() - 2;
const MAX_KEY: usize = 16;
const MAX_MSG_ENCODED: usize = 2732;
const MAX_MSG: usize = 2048;
const MAX_TITLE_ENCODED: usize = 256;
const MAX_TITLE: usize = 192;
const MAX_APP: usize = 32;
const MAX_ID: usize = 128;
const MAX_ID_SEGMENT: usize = 32;
const MAX_ID_DEPTH: usize = 8;
/// What an `OSC 133 ; A` may carry in options before its terminator.
const MAX_PROMPT_OPTIONS: usize = 512;

/// The most messages [`Record::line`] repeats, so a roster row stays a row.
pub const MAX_LINE_MSG: usize = 160;

/// A record's state, the `state` key's closed set.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum State {
    Idle,
    Working,
    Done,
    Blocked,
    Error,
    /// Not a state: the report removes its record and everything beneath it.
    Clear,
}

impl State {
    pub fn word(self) -> &'static str {
        match self {
            State::Idle => "idle",
            State::Working => "working",
            State::Done => "done",
            State::Blocked => "blocked",
            State::Error => "error",
            State::Clear => "clear",
        }
    }

    pub fn of(word: &str) -> Option<State> {
        match word {
            "idle" => Some(State::Idle),
            "working" => Some(State::Working),
            "done" => Some(State::Done),
            "blocked" => Some(State::Blocked),
            "error" => Some(State::Error),
            "clear" => Some(State::Clear),
            _ => None,
        }
    }

    /// `done` and `error` stay after the program is gone, for the user to find.
    pub fn outlives_program(self) -> bool {
        matches!(self, State::Done | State::Error)
    }

    /// The states a `progress` belongs to.
    pub fn carries_progress(self) -> bool {
        matches!(self, State::Working | State::Blocked)
    }
}

/// Why a record is blocked, the `kind` key's closed set.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
    /// Approval to do something.
    Permission,
    /// The user must type an answer.
    Question,
    /// A login, a token, a credential.
    Auth,
}

impl Kind {
    pub fn word(self) -> &'static str {
        match self {
            Kind::Permission => "permission",
            Kind::Question => "question",
            Kind::Auth => "auth",
        }
    }

    pub fn of(word: &str) -> Option<Kind> {
        match word {
            "permission" => Some(Kind::Permission),
            "question" => Some(Kind::Question),
            "auth" => Some(Kind::Auth),
            _ => None,
        }
    }

    /// An approval or a question belongs to the turn that is running; a sign-in outlives it.
    pub fn turn_scoped(self) -> bool {
        matches!(self, Kind::Permission | Kind::Question)
    }
}

/// One report as the wire carried it. `id` is `None` for the root record, the program itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    pub id: Option<String>,
    pub state: State,
    pub kind: Option<Kind>,
    pub progress: Option<u8>,
    pub app: Option<String>,
    pub title: Option<String>,
    pub msg: Option<String>,
}

/// What one sequence said: the feature-detection probe, or a report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Message {
    Query,
    Report(Report),
}

/// Something the byte stream said that changes a terminal's records.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    Message(Message),
    /// `OSC 133 ; A`: a new shell prompt, so the program is over.
    PromptStart,
    /// RIS: every record goes.
    FullReset,
}

/// The only bytes a supporting terminal writes back: `?`, then the states and kinds it takes. The
/// lists are fixed, so a program can fall back instead of guessing.
pub fn query_reply() -> &'static [u8] {
    b"\x1b]7501;?:states=idle,working,done,blocked,error:kinds=permission,question,auth\x1b\\"
}

/// Parse the body between `OSC 7501 ;` and its terminator. `None` is "ignore": no state, a bad id,
/// over a limit, text that would not decode. Unknown keys are skipped, which is how it is extended.
pub fn parse_body(body: &[u8]) -> Option<Message> {
    if body.len() > MAX_BODY {
        return None;
    }
    if body.trim_ascii() == b"?" {
        return Some(Message::Query);
    }
    let mut pairs: Vec<(&[u8], &[u8])> = Vec::new();
    let mut msg = None;
    let mut title = None;
    for pair in body.split(|&b| b == b':') {
        let Some(eq) = pair.iter().position(|&b| b == b'=') else {
            continue;
        };
        let (key, value) = (pair[..eq].trim_ascii(), pair[eq + 1..].trim_ascii());
        // Why per occurrence and before the grammar skip: a broken cap voids the report, even when
        // a well-formed duplicate follows it.
        if key.len() > MAX_KEY
            || (key == b"app" && value.len() > MAX_APP)
            || (key == b"msg" && value.len() > MAX_MSG_ENCODED)
            || (key == b"title" && value.len() > MAX_TITLE_ENCODED)
            || (key == b"id" && !valid_id(value))
        {
            return None;
        }
        // A malformed pair is skipped; the rest of the report still applies.
        if !is_key(key) || !is_value(value) {
            continue;
        }
        if key == b"msg" || key == b"title" {
            let text = decode_text(value, if key == b"msg" { MAX_MSG } else { MAX_TITLE })?;
            if key == b"msg" {
                msg = Some(text);
            } else {
                title = Some(text);
            }
            continue;
        }
        pairs.retain(|(k, _)| *k != key);
        pairs.push((key, value));
    }
    let get = |key: &[u8]| pairs.iter().find(|(k, _)| *k == key).map(|(_, v)| *v);
    let state = State::of(std::str::from_utf8(get(b"state")?).ok()?)?;
    let mut report = Report {
        id: get(b"id").map(|v| String::from_utf8_lossy(v).into_owned()),
        state,
        kind: None,
        progress: None,
        app: None,
        title: None,
        msg: None,
    };
    if state == State::Blocked
        && let Some(kind) = get(b"kind")
            .and_then(|v| std::str::from_utf8(v).ok())
            .and_then(Kind::of)
    {
        report.kind = Some(kind);
    }
    if state.carries_progress()
        && let Some(progress) = get(b"progress").and_then(progress_of)
    {
        report.progress = Some(progress);
    }
    if let Some(app) = get(b"app").filter(|a| is_app(a)) {
        report.app = Some(String::from_utf8_lossy(app).into_owned());
    }
    report.msg = msg.filter(|m| !m.is_empty());
    report.title = title.filter(|t| !t.is_empty());
    Some(Message::Report(report))
}

fn is_key(key: &[u8]) -> bool {
    !key.is_empty() && key.iter().all(|b| b.is_ascii_lowercase())
}

fn is_value(value: &[u8]) -> bool {
    value
        .iter()
        .all(|b| b.is_ascii_alphanumeric() || b"_.,+/=-".contains(b))
}

fn is_app(app: &[u8]) -> bool {
    !app.is_empty()
        && app
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || b"_.+-".contains(b))
}

fn valid_id(id: &[u8]) -> bool {
    if id.len() > MAX_ID {
        return false;
    }
    let segments: Vec<&[u8]> = id.split(|&b| b == b'/').collect();
    segments.len() <= MAX_ID_DEPTH
        && segments
            .iter()
            .all(|s| !s.is_empty() && s.len() <= MAX_ID_SEGMENT && is_app(s))
}

/// `0*(\d{1,3})`, at most 100; anything else reads as absent.
fn progress_of(value: &[u8]) -> Option<u8> {
    if !value.iter().all(u8::is_ascii_digit) {
        return None;
    }
    let digits = &value[value.iter().position(|&b| b != b'0').unwrap_or(value.len())..];
    if digits.len() > 3 {
        return None;
    }
    // All zeros: `000` is a zero written three times.
    let n = if digits.is_empty() {
        0
    } else {
        std::str::from_utf8(digits).ok()?.parse::<u16>().ok()?
    };
    (n <= 100).then_some(n as u8)
}

/// Standard base64 of UTF-8, padding optional, to one line with no control character in it.
fn decode_text(encoded: &[u8], max: usize) -> Option<String> {
    let text = encoded
        .strip_suffix(b"==")
        .or_else(|| encoded.strip_suffix(b"="))
        .unwrap_or(encoded);
    if text
        .iter()
        .any(|b| !(b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/')))
    {
        return None;
    }
    let mut out = Vec::with_capacity(text.len() / 4 * 3 + 2);
    for quad in text.chunks(4) {
        let mut n = 0u32;
        // A trailing byte count of 1 is not base64: no three bytes end in one.
        if quad.len() % 4 == 1 {
            return None;
        }
        for (shift, b) in [18u32, 12, 6, 0].into_iter().zip(quad) {
            n |= u32::from(sextet(*b)?) << shift;
        }
        out.extend_from_slice(&n.to_be_bytes()[1..1 + quad.len() * 3 / 4]);
    }
    if out.len() > max {
        return None;
    }
    let text = std::str::from_utf8(&out).ok()?;
    if text
        .chars()
        .any(|c| matches!(c, '\u{0}'..='\u{1f}' | '\u{7f}'..='\u{9f}'))
    {
        return None;
    }
    Some(text.to_string())
}

fn sextet(b: u8) -> Option<u8> {
    match b {
        b'A'..=b'Z' => Some(b - b'A'),
        b'a'..=b'z' => Some(b - b'a' + 26),
        b'0'..=b'9' => Some(b - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

/// The stateful scanner for one byte stream: the sequences in it, in order, with the offset in the
/// chunk just past each. Nothing is stripped; a sequence split across two reads is one sequence.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Scanner {
    pending: Vec<u8>,
}

/// Where an `OSC` frame ends: the index, how many bytes the terminator took (an `ESC` that is not
/// `ST` takes none and is read again), and whether `CAN`/`SUB` aborted it.
struct FrameEnd {
    at: usize,
    len: usize,
    aborted: bool,
}

impl Scanner {
    pub fn new() -> Scanner {
        Scanner::default()
    }

    /// The bytes kept from the last [`Scanner::feed`] that may still complete a sequence.
    pub fn pending(&self) -> &[u8] {
        &self.pending
    }

    pub fn feed(&mut self, bytes: &[u8]) -> Vec<(usize, Event)> {
        if self.pending.is_empty() && !bytes.contains(&0x1b) {
            return Vec::new();
        }
        let mut data = std::mem::take(&mut self.pending);
        let carried = data.len();
        data.extend_from_slice(bytes);
        let mut events = Vec::new();
        let mut cursor = 0;
        while cursor < data.len() {
            let Some(at) = data[cursor..].iter().position(|&b| b == 0x1b) else {
                break;
            };
            let esc = cursor + at;
            let rest = &data[esc..];
            if rest.starts_with(FULL_RESET) {
                cursor = esc + FULL_RESET.len();
                events.push((past(cursor, carried), Event::FullReset));
                continue;
            }
            if rest.starts_with(PROMPT_START) {
                match prompt_start(&data, esc) {
                    Found::Yes(end, aborted) => {
                        cursor = end;
                        if !aborted {
                            events.push((past(cursor, carried), Event::PromptStart));
                        }
                    }
                    Found::NotYet => {
                        self.pending = rest.to_vec();
                        break;
                    }
                    Found::No => cursor = esc + PROMPT_START.len(),
                }
                continue;
            }
            if !rest.starts_with(INTRO) {
                if rest.len() < INTRO.len() && MARKERS.iter().any(|m| m.starts_with(rest)) {
                    self.pending = rest.to_vec();
                    break;
                }
                cursor = esc + 1;
                continue;
            }
            let body_start = esc + INTRO.len();
            match frame_end(&data, body_start, body_start + MAX_BODY + 1) {
                None => {
                    // Why the one extra byte: a trailing `ESC` may be the start of the `ST` of a
                    // body already at the cap. Past that the frame is over the cap and discarded.
                    let slack = usize::from(data.last() == Some(&0x1b));
                    if data.len() - body_start <= MAX_BODY + slack {
                        self.pending = rest.to_vec();
                        break;
                    }
                    cursor = body_start;
                }
                Some(end) => {
                    cursor = end.at + end.len;
                    if !end.aborted
                        && let Some(message) = parse_body(&data[body_start..end.at])
                    {
                        events.push((past(cursor, carried), Event::Message(message)));
                    }
                }
            }
        }
        events
    }
}

/// The offset in the chunk just fed, which is where the carried bytes end.
fn past(end_in_data: usize, carried: usize) -> usize {
    end_in_data.saturating_sub(carried)
}

enum Found {
    Yes(usize, bool),
    NotYet,
    No,
}

/// Whether `OSC 133 ; A` at `esc` is whole, and where it ends. `133;AB` is another mark, and a
/// frame cut in half must not end a program that is still running.
fn prompt_start(data: &[u8], esc: usize) -> Found {
    let after = esc + PROMPT_START.len();
    let next = data.get(after).copied();
    let starts = matches!(next, Some(0x07 | 0x1b | 0x3b));
    if (starts || next.is_none())
        && let Some(end) = frame_end(data, after, after + MAX_PROMPT_OPTIONS)
    {
        return Found::Yes(end.at + end.len, end.aborted);
    }
    if (next.is_none() || starts) && data.len() - after < MAX_PROMPT_OPTIONS {
        return Found::NotYet;
    }
    Found::No
}

/// `BEL`, `ST`, or - as xterm does - an `ESC` that is not `ST`; `CAN`/`SUB` abort. `None` while
/// the frame can still complete, or once the bound is passed without a terminator.
fn frame_end(data: &[u8], from: usize, limit: usize) -> Option<FrameEnd> {
    let end = limit.min(data.len());
    for at in from..end {
        match data[at] {
            0x07 => {
                return Some(FrameEnd {
                    at,
                    len: 1,
                    aborted: false,
                });
            }
            0x18 | 0x1a => {
                return Some(FrameEnd {
                    at,
                    len: 1,
                    aborted: true,
                });
            }
            0x1b => {
                return Some(FrameEnd {
                    at,
                    len: if data.get(at + 1) == Some(&0x5c) {
                        2
                    } else {
                        0
                    },
                    aborted: false,
                });
            }
            _ => {}
        }
    }
    None
}

/// The records one terminal holds, newest update last. A record is exactly the keys of the last
/// report that used its id, and `clear` takes the record and everything beneath it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Records {
    rows: Vec<Row>,
}

/// The spec's ceiling; past it the record updated least recently makes room.
pub const MAX_RECORDS: usize = 256;

#[derive(Debug, Clone, PartialEq, Eq)]
struct Row {
    /// Empty for the root record.
    key: String,
    record: Record,
    own_app: Option<String>,
}

/// A record as a terminal shows it: [`Report`] with the `app` resolved down from the nearest
/// ancestor that has one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Record {
    pub id: Option<String>,
    pub state: State,
    pub kind: Option<Kind>,
    pub progress: Option<u8>,
    pub app: Option<String>,
    pub title: Option<String>,
    pub msg: Option<String>,
}

impl Record {
    /// `blocked: permission · approve Write: src/lib.rs`, `working`, `done: 3 files changed`.
    pub fn line(&self) -> String {
        let mut line = String::from(self.state.word());
        if let Some(kind) = self.kind.filter(|_| self.state == State::Blocked) {
            line.push_str(": ");
            line.push_str(kind.word());
        }
        if let Some(msg) = self.msg.as_deref().filter(|m| !m.trim().is_empty()) {
            line.push_str(" \u{b7} ");
            line.push_str(&one_line(msg, MAX_LINE_MSG));
        }
        line
    }
}

/// One line, at most `max` characters, the rest an ellipsis: a message is one line by the spec, and
/// a roster row is a row.
pub fn one_line(text: &str, max: usize) -> String {
    let mut out: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if out.chars().count() > max {
        out = out.chars().take(max.saturating_sub(1)).collect::<String>() + "\u{2026}";
    }
    out
}

impl Records {
    pub fn new() -> Records {
        Records::default()
    }

    /// Apply a report. `true` when a record changed.
    pub fn apply(&mut self, report: &Report) -> bool {
        let key = report.id.clone().unwrap_or_default();
        if report.state == State::Clear {
            if report.id.is_none() {
                return self.reset();
            }
            let before = self.rows.len();
            self.rows
                .retain(|r| r.key.is_empty() || !at_or_beneath(&r.key, &key));
            return self.rows.len() != before;
        }
        // Each report replaces its record whole: a key missing here is missing afterwards.
        self.rows.retain(|r| r.key != key);
        if self.rows.len() >= MAX_RECORDS {
            self.rows.remove(0);
        }
        self.rows.push(Row {
            key,
            record: Record {
                id: report.id.clone(),
                state: report.state,
                kind: report.kind,
                progress: report.progress,
                app: None,
                title: report.title.clone(),
                msg: report.msg.clone(),
            },
            own_app: report.app.clone(),
        });
        true
    }

    /// The program ended (a new prompt, the pty closed): `done` and `error` stay for the user.
    pub fn end_program(&mut self) -> bool {
        let before = self.rows.len();
        self.rows.retain(|r| r.record.state.outlives_program());
        self.rows.len() != before
    }

    /// RIS, or a `clear` with no id: every record goes.
    pub fn reset(&mut self) -> bool {
        let had = !self.rows.is_empty();
        self.rows.clear();
        had
    }

    /// Apply a scanner's events in order; a probe changes nothing. `true` when a record changed.
    pub fn observe(&mut self, events: &[(usize, Event)]) -> bool {
        let mut changed = false;
        for (_, event) in events {
            changed |= match event {
                Event::Message(Message::Report(report)) => self.apply(report),
                Event::Message(Message::Query) => false,
                Event::PromptStart => self.end_program(),
                Event::FullReset => self.reset(),
            };
        }
        changed
    }

    /// The root record, the program itself.
    pub fn root(&self) -> Option<Record> {
        self.resolve("")
    }

    /// The record with `id`, or `None` when none is held under it.
    pub fn get(&self, id: &str) -> Option<Record> {
        self.resolve(id)
    }

    /// The non-root records, oldest update first.
    pub fn children(&self) -> Vec<Record> {
        self.rows
            .iter()
            .filter(|r| !r.key.is_empty())
            .filter_map(|r| self.resolve(&r.key))
            .collect()
    }

    /// How many records are held, the root among them.
    pub fn len(&self) -> usize {
        self.rows.len()
    }

    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    fn resolve(&self, key: &str) -> Option<Record> {
        let row = self.rows.iter().find(|r| r.key == key)?;
        let mut record = row.record.clone();
        record.app = row.own_app.clone().or_else(|| self.inherited_app(key));
        Some(record)
    }

    fn inherited_app(&self, key: &str) -> Option<String> {
        let mut at = key;
        while !at.is_empty() {
            let parent = match at.rfind('/') {
                Some(slash) => &at[..slash],
                None => "",
            };
            if let Some(app) = self
                .rows
                .iter()
                .find(|r| r.key == parent)
                .and_then(|r| r.own_app.clone())
            {
                return Some(app);
            }
            at = parent;
        }
        None
    }
}

fn at_or_beneath(id: &str, ancestor: &str) -> bool {
    id == ancestor || id.starts_with(&format!("{ancestor}/"))
}

/// The records a byte stream leaves, for a caller that wants the answer and not the events.
pub fn records_of(chunks: &[&[u8]]) -> (Scanner, Records) {
    let mut scanner = Scanner::new();
    let mut records = Records::new();
    for chunk in chunks {
        records.observe(&scanner.feed(chunk));
    }
    (scanner, records)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Standard base64 with padding, as the programs write it.
    fn b64(bytes: &[u8]) -> String {
        const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut out = String::new();
        for triple in bytes.chunks(3) {
            let b = [
                triple[0],
                triple.get(1).copied().unwrap_or(0),
                triple.get(2).copied().unwrap_or(0),
            ];
            let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
            out.push(A[(n >> 18 & 63) as usize] as char);
            out.push(A[(n >> 12 & 63) as usize] as char);
            out.push(if triple.len() > 1 {
                A[(n >> 6 & 63) as usize] as char
            } else {
                '='
            });
            out.push(if triple.len() > 2 {
                A[(n & 63) as usize] as char
            } else {
                '='
            });
        }
        out
    }

    fn report(body: &str) -> Option<Report> {
        match parse_body(body.as_bytes())? {
            Message::Report(report) => Some(report),
            Message::Query => panic!("{body:?} read as a probe"),
        }
    }

    fn idle() -> Report {
        Report {
            id: None,
            state: State::Idle,
            kind: None,
            progress: None,
            app: None,
            title: None,
            msg: None,
        }
    }

    fn fed(chunks: &[&[u8]]) -> Vec<(usize, Event)> {
        let mut scanner = Scanner::new();
        let mut out = Vec::new();
        for chunk in chunks {
            out.extend(scanner.feed(chunk));
        }
        out
    }

    fn whole(bytes: &[u8]) -> Vec<(usize, Event)> {
        fed(&[bytes])
    }

    /// The events without their offsets, which move with the split.
    fn bare(events: &[(usize, Event)]) -> Vec<Event> {
        events.iter().map(|(_, e)| e.clone()).collect()
    }

    /// One fixture line back to bytes: `\e`, `\\`, `\n`, `\r`, `\t`, `\xNN`, anything else itself.
    fn unescape(line: &str) -> Vec<u8> {
        let mut out = Vec::new();
        let mut it = line.chars().peekable();
        while let Some(c) = it.next() {
            if c != '\\' {
                let mut buf = [0u8; 4];
                out.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
                continue;
            }
            match it.next() {
                Some('e') => out.push(0x1b),
                Some('\\') => out.push(b'\\'),
                Some('n') => out.push(b'\n'),
                Some('r') => out.push(b'\r'),
                Some('t') => out.push(b'\t'),
                Some('x') => {
                    let hex: String = it.by_ref().take(2).collect();
                    out.push(u8::from_str_radix(&hex, 16).expect("two hex digits"));
                }
                other => panic!("unknown escape {other:?} in {line:?}"),
            }
        }
        out
    }

    /// A fixture's reads, in order: every line that is not a comment.
    fn fixture(text: &str) -> Vec<Vec<u8>> {
        text.lines()
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
            .map(unescape)
            .collect()
    }

    const CLAUDE: &str = include_str!("../fixtures/program-status/claude-2.1.358-bare-pty.txt");

    fn plain(state: State) -> Event {
        Event::Message(Message::Report(Report { state, ..idle() }))
    }

    fn said(state: State, kind: Option<Kind>, msg: Option<&str>) -> Event {
        Event::Message(Message::Report(Report {
            id: None,
            state,
            kind,
            progress: None,
            app: Some("claude-code".into()),
            title: None,
            msg: msg.map(str::to_string),
        }))
    }

    /// The spec's own example.
    #[test]
    fn the_spec_example_is_a_blocked_record_with_a_decoded_message() {
        let msg = "Apply 3 to add, 1 to change, 0 to destroy?";
        assert_eq!(
            parse_body(
                &format!(
                    "state=blocked:kind=permission:app=terraform:msg={}",
                    b64(msg.as_bytes())
                )
                .into_bytes()
            ),
            Some(Message::Report(Report {
                id: None,
                state: State::Blocked,
                kind: Some(Kind::Permission),
                progress: None,
                app: Some("terraform".into()),
                title: None,
                msg: Some(msg.into()),
            }))
        );
        assert_eq!(
            parse_body(b"state=working:app=brew:msg=SW5zdGFsbGluZyB1cGRhdGVz"),
            Some(Message::Report(Report {
                msg: Some("Installing updates".into()),
                state: State::Working,
                app: Some("brew".into()),
                ..idle()
            }))
        );
        assert_eq!(
            parse_body(b"state=blocked:kind=auth:app=brew:msg=UGFzc3dvcmQgcmVxdWlyZWQgdG8gaW5zdGFsbCB1cGRhdGVz"),
            Some(Message::Report(Report {
                state: State::Blocked,
                kind: Some(Kind::Auth),
                msg: Some("Password required to install updates".into()),
                app: Some("brew".into()),
                ..idle()
            }))
        );
    }

    /// A malformed id never falls back to the root record, which it would else overwrite.
    #[test]
    fn a_report_without_a_state_or_with_a_malformed_id_is_ignored() {
        assert_eq!(parse_body(b"app=x"), None);
        assert_eq!(parse_body(b"state=paused"), None);
        assert_eq!(parse_body(b"state=working:id=a//b"), None);
        assert_eq!(parse_body(b"state=working:id=a/"), None);
        assert_eq!(parse_body(b"state=working:id=/a"), None);
        assert_eq!(
            parse_body(format!("state=working:id={}", "a/".repeat(8) + "a").as_bytes()),
            None
        );
        assert_eq!(
            report("state=working:id=a/b/c").unwrap().id.as_deref(),
            Some("a/b/c")
        );
    }

    /// Every occurrence of a capped key is checked, so a duplicate cannot launder an over-limit one.
    #[test]
    fn a_report_over_a_limit_is_discarded_whole() {
        assert_eq!(
            parse_body(format!("state=working:{}=v", "k".repeat(17)).as_bytes()),
            None
        );
        let oversized = b64(&[b'x'; 2049]);
        assert_eq!(
            parse_body(format!("state=done:msg={oversized}:msg={}", b64(b"ok")).as_bytes()),
            None
        );
        let title = b64(&[b't'; 193]);
        assert_eq!(
            parse_body(format!("state=done:title={title}:title=e").as_bytes()),
            None
        );
        assert_eq!(
            parse_body(format!("state=clear:app={}", "a".repeat(33)).as_bytes()),
            None
        );
        let id = "a".repeat(129);
        assert_eq!(
            parse_body(format!("state=clear:id={id}:id=ok").as_bytes()),
            None
        );
        // At the caps themselves.
        assert_eq!(
            report(&format!("state=done:msg={}", b64(&[b'x'; 2048])))
                .unwrap()
                .msg
                .as_deref()
                .map(str::len),
            Some(2048)
        );
        assert_eq!(
            report(&format!("state=idle:app={}", "a".repeat(32)))
                .unwrap()
                .app
                .as_deref(),
            Some("a".repeat(32).as_str())
        );
    }

    #[test]
    fn the_caps_count_bytes_not_characters() {
        let e = "é".repeat(8);
        assert_eq!(report(&format!("state=idle:{e}=v")), Some(idle()));
        assert_eq!(parse_body(format!("state=idle:{e}k=v").as_bytes()), None);
        let e = "é".repeat(16);
        assert_eq!(report(&format!("state=idle:app={e}")), Some(idle()));
        assert_eq!(parse_body(format!("state=idle:app={e}a").as_bytes()), None);
        // A value that is no base64 is a malformed pair, skipped; one byte over the cap voids the report.
        let e = "é".repeat(128);
        assert_eq!(report(&format!("state=idle:title={e}")), Some(idle()));
        assert_eq!(
            parse_body(format!("state=idle:title={e}a").as_bytes()),
            None
        );
    }

    #[test]
    fn the_body_is_capped_at_4087_bytes() {
        let at_cap = format!("state=idle:x={}", "é".repeat(2037));
        assert_eq!(at_cap.len(), MAX_BODY);
        assert_eq!(parse_body(at_cap.as_bytes()), Some(Message::Report(idle())));
        assert_eq!(parse_body(format!("{at_cap}a").as_bytes()), None);
        assert_eq!(MAX_SEQUENCE - MAX_BODY, 9);
    }

    #[test]
    fn a_malformed_pair_is_skipped_whitespace_is_trimmed_and_the_last_repeat_wins() {
        assert_eq!(
            report(" state = idle :junk:K=v:app=a:app=b:x=has space"),
            Some(Report {
                app: Some("b".into()),
                ..idle()
            })
        );
        assert_eq!(
            report("state=working:app=a:app=has space"),
            Some(Report {
                state: State::Working,
                app: Some("a".into()),
                ..idle()
            })
        );
    }

    #[test]
    fn kind_belongs_to_blocked_and_progress_to_the_live_states() {
        let working = report("state=working:kind=permission:progress=40").unwrap();
        assert_eq!((working.kind, working.progress), (None, Some(40)));
        assert_eq!(
            report("state=working:progress=101"),
            Some(Report {
                state: State::Working,
                ..idle()
            })
        );
        assert_eq!(
            report("state=working:progress=0050").unwrap().progress,
            Some(50)
        );
        assert_eq!(
            report("state=blocked:progress=000").unwrap().progress,
            Some(0)
        );
        assert_eq!(
            report("state=blocked:progress=0101").unwrap().progress,
            None
        );
        assert_eq!(report("state=working:progress=1e2").unwrap().progress, None);
        assert_eq!(
            report("state=done:progress=50"),
            Some(Report {
                state: State::Done,
                ..idle()
            })
        );
        assert_eq!(
            report("state=blocked:kind=unknown"),
            Some(Report {
                state: State::Blocked,
                ..idle()
            })
        );
        assert_eq!(
            report("state=blocked:kind=question").unwrap().kind,
            Some(Kind::Question)
        );
    }

    #[test]
    fn text_with_a_control_character_or_bad_base64_discards_the_report() {
        assert_eq!(
            parse_body(format!("state=done:msg={}", b64(b"two\nlines")).as_bytes()),
            None
        );
        assert_eq!(
            parse_body(format!("state=done:title={}", b64(&[0xc2, 0x85])).as_bytes()),
            None
        );
        assert_eq!(parse_body(b"state=done:msg=a-b_"), None);
        assert_eq!(parse_body(b"state=done:msg=abcde"), None);
        // Out of the value's alphabet is a malformed pair, which is skipped rather than fatal.
        assert_eq!(
            report("state=done:msg=@@@@"),
            Some(Report {
                state: State::Done,
                ..idle()
            })
        );
        assert_eq!(
            parse_body(format!("state=done:msg={}", b64(&[0xff, 0xfe])).as_bytes()),
            None
        );
        assert_eq!(report("state=done:msg=").unwrap().msg, None);
    }

    #[test]
    fn the_probe_is_a_body_of_one_question_mark() {
        assert_eq!(parse_body(b"?"), Some(Message::Query));
        assert_eq!(parse_body(b" ? "), Some(Message::Query));
        // The reply, echoed into the output, is not a probe and not a report.
        let reply = query_reply();
        assert_eq!(parse_body(&reply[INTRO.len()..reply.len() - 2]), None);
    }

    #[test]
    fn the_reply_names_every_state_and_kind() {
        assert_eq!(
            query_reply(),
            b"\x1b]7501;?:states=idle,working,done,blocked,error:kinds=permission,question,auth\x1b\\".as_slice()
        );
    }

    /// A pty cuts anywhere; the probe arrives with the queries behind it in one read, or alone.
    #[test]
    fn a_sequence_is_found_however_the_reads_cut_it() {
        let stream =
            b"\x1b[>0q\x1b[?u\x1b]7501;?\x07\x1b[c\x1b]7501;state=idle:app=claude-code\x07text";
        let want = vec![
            (18, Event::Message(Message::Query)),
            (55, said(State::Idle, None, None)),
        ];
        assert_eq!(whole(stream), want);
        let want_bare = bare(&want);
        for i in 0..stream.len() {
            let got = fed(&[&stream[..i], &stream[i..]]);
            assert_eq!(bare(&got), want_bare, "split at {i}");
        }
        let bytes: Vec<&[u8]> = stream.chunks(1).collect();
        assert_eq!(bare(&fed(&bytes)), want_bare);
        // `ST` ends a frame as `BEL` does, and a frame split inside its `ST` is one frame.
        let st = b"\x1b]7501;state=done\x1b\\";
        assert_eq!(whole(st), vec![(st.len(), plain(State::Done))]);
        assert_eq!(
            bare(&fed(&[&st[..st.len() - 1], &st[st.len() - 1..]])),
            bare(&whole(st))
        );
        assert_eq!(whole(st).len(), 1);
    }

    /// The real bytes, as the reads delivered them: the probe answered, then every state the run went
    /// through, in the order the program wrote them.
    #[test]
    fn the_claude_fixture_reads_as_the_run_it_was() {
        let reads = fixture(CLAUDE);
        let permission = "approve Write: /tmp/osc7501-scratch/hello.txt";
        let question = "answer: Which colour do you prefer, red or blue? (Red \u{b7} Blue)";
        let child = Event::Message(Message::Report(Report {
            id: Some("a858e5b4fe91aca30".into()),
            state: State::Working,
            kind: None,
            progress: None,
            app: Some("claude-code".into()),
            title: Some("Compute 17*23".into()),
            msg: None,
        }));
        let clear_child = Event::Message(Message::Report(Report {
            id: Some("a858e5b4fe91aca30".into()),
            state: State::Clear,
            ..idle()
        }));
        let want = vec![
            vec![(18, Event::Message(Message::Query))],
            vec![],
            vec![(34, said(State::Idle, None, None))],
            vec![(37, said(State::Working, None, None))],
            vec![(34, said(State::Done, None, None))],
            vec![(37, said(State::Working, None, None))],
            vec![(
                118,
                said(State::Blocked, Some(Kind::Permission), Some(permission)),
            )],
            vec![(34, said(State::Idle, None, None))],
            vec![(37, said(State::Working, None, None))],
            vec![(
                140,
                said(State::Blocked, Some(Kind::Question), Some(question)),
            )],
            vec![(37, said(State::Working, None, None))],
            vec![(34, said(State::Done, None, None))],
            vec![(37, said(State::Working, None, None))],
            vec![(85, child)],
            vec![(40, clear_child)],
            vec![(34, said(State::Done, None, None))],
            vec![(
                118,
                Event::Message(Message::Report(Report {
                    state: State::Clear,
                    ..idle()
                })),
            )],
        ];
        let got: Vec<Vec<(usize, Event)>> = reads.iter().map(|r| whole(r)).collect();
        assert_eq!(
            got.len(),
            want.len(),
            "one kept read per line of the fixture"
        );
        for (i, (g, w)) in got.iter().zip(&want).enumerate() {
            assert_eq!(g, w, "read {i}");
        }
        // And the same reads fed as one stream give the same events in the same order.
        let mut one = Vec::new();
        for r in &reads {
            one.extend_from_slice(r);
        }
        assert_eq!(
            bare(&whole(&one)),
            bare(&want.iter().flatten().cloned().collect::<Vec<_>>())
        );
        // The records the run leaves: the exit cleared everything.
        let (_, records) = records_of(&reads.iter().map(Vec::as_slice).collect::<Vec<_>>());
        assert!(records.is_empty());
    }

    #[test]
    fn a_prompt_start_ends_the_program_and_a_full_reset_clears() {
        assert_eq!(whole(b"\x1b]133;A\x07"), vec![(8, Event::PromptStart)]);
        assert_eq!(
            whole(b"\x1b]133;A;kind=prompt\x07"),
            vec![(20, Event::PromptStart)]
        );
        assert_eq!(whole(b"\x1b]133;A\x1b\\"), vec![(9, Event::PromptStart)]);
        assert_eq!(whole(b"\x1bc"), vec![(2, Event::FullReset)]);
        // Another mark, and an aborted one, end nothing.
        assert_eq!(whole(b"\x1b]133;AB\x07"), vec![]);
        assert_eq!(whole(b"\x1b]133;B\x07"), vec![]);
        assert_eq!(whole(b"\x1b]133;A\x18"), vec![]);
        assert_eq!(
            whole(b"\x1b]133;A\x1bX"),
            vec![(7, Event::PromptStart)],
            "an ESC that is not ST ends the frame, as xterm does"
        );
        // One cut in half is held until its terminator arrives.
        assert_eq!(whole(b"\x1b]133;A"), vec![]);
        let mut scanner = Scanner::new();
        assert_eq!(scanner.feed(b"\x1b]133;A;foo=bar"), vec![]);
        assert_eq!(scanner.pending(), b"\x1b]133;A;foo=bar");
        assert_eq!(scanner.feed(b"\x07after"), vec![(1, Event::PromptStart)]);
        assert_eq!(scanner.pending(), b"");
    }

    #[test]
    fn an_aborted_or_oversized_frame_is_dropped_and_scanning_goes_on() {
        assert_eq!(
            whole(b"\x1b]7501;state=idle\x18\x1b]7501;state=done\x07"),
            vec![(36, plain(State::Done))]
        );
        assert_eq!(
            whole(b"\x1b]7501;state=idle\x1a\x1b]7501;state=done\x07"),
            vec![(36, plain(State::Done))]
        );
        let long = format!(
            "\x1b]7501;state=idle:{}\x07\x1b]7501;state=done\x07",
            "a".repeat(5000)
        );
        let bytes = long.as_bytes();
        assert_eq!(bare(&whole(bytes)), vec![plain(State::Done)]);
        assert_eq!(
            bare(&fed(&[&bytes[..3000], &bytes[3000..]])),
            vec![plain(State::Done)]
        );
        // A frame at the cap is a report, and one byte over it is not.
        let at_cap = format!("\x1b]7501;state=idle:x={}\x07", "a".repeat(MAX_BODY - 13));
        assert_eq!(whole(at_cap.as_bytes()).len(), 1);
        let over = format!("\x1b]7501;state=idle:x={}\x07", "a".repeat(MAX_BODY - 12));
        assert_eq!(whole(over.as_bytes()), vec![]);
    }

    #[test]
    fn other_sequences_and_text_are_left_alone() {
        let stream = b"\x1b]0;a title with \x1b inside\x07after \x1b]8;;https://x\x07link\x1b]8;;\x07\x1b[31mred\x1b[0m \x1b[?1049h\x1b]7501;state=working\x07plain";
        assert_eq!(whole(stream), vec![(99, plain(State::Working))]);
        assert_eq!(whole(b"no escapes at all"), vec![]);
        assert_eq!(
            whole(b"\x1b]7501;?\x07\x1b]7501;?\x07"),
            vec![
                (9, Event::Message(Message::Query)),
                (18, Event::Message(Message::Query)),
            ]
        );
        // A frame an `ESC` that is not `ST` closes is still read, and the `ESC` is read again.
        assert_eq!(
            whole(b"\x1b]7501;state=error\x1bX\x1b]7501;?\x07"),
            vec![
                (18, plain(State::Error)),
                (29, Event::Message(Message::Query)),
            ]
        );
    }

    /// The spec's "several records" example: children, an inherited app, and clears.
    #[test]
    fn a_report_replaces_its_record_whole_and_clear_takes_the_subtree() {
        let chunks: Vec<&[u8]> = vec![
            b"\x1b]7501;state=working:app=deploy:msg=RGVwbG95aW5nIHYyLjQuMQ==\x07",
            b"\x1b]7501;state=working:id=us-east:title=VVMgRWFzdA==:progress=40:msg=UHVzaGluZyBpbWFnZQ==\x07",
            b"\x1b]7501;state=blocked:kind=permission:id=eu-west:title=RVUgV2VzdA==:msg=QXBwcm92ZSBkZXBsb3kgdG8gZXUtd2VzdCAocHJvZHVjdGlvbik/\x07",
        ];
        let (_, records) = records_of(&chunks);
        assert_eq!(records.len(), 3);
        let east = records.get("us-east").expect("the us-east record");
        assert_eq!(east.app.as_deref(), Some("deploy"));
        assert_eq!(east.progress, Some(40));
        assert_eq!(east.line(), "working \u{b7} Pushing image");
        assert_eq!(
            records.get("eu-west").expect("the eu-west record").line(),
            "blocked: permission \u{b7} Approve deploy to eu-west (production)?"
        );
        assert_eq!(records.children().len(), 2);
        let mut records = records;
        assert!(
            records.apply(
                &report("state=done:id=us-east:title=VVMgRWFzdA==:msg=SGVhbHRoeQ==").unwrap()
            )
        );
        assert_eq!(
            records.get("us-east").unwrap().progress,
            None,
            "a key missing from the report is missing afterwards"
        );
        assert!(records.apply(&report("state=clear:id=us-east").unwrap()));
        assert!(records.apply(&report("state=clear:id=eu-west").unwrap()));
        assert!(records.children().is_empty());
        assert!(
            !records.apply(&report("state=clear:id=nobody").unwrap()),
            "nothing beneath it: no change"
        );
        assert!(
            records
                .apply(&report("state=done:app=deploy:msg=RGVwbG95ZWQgdG8gMyByZWdpb25z").unwrap())
        );
        assert_eq!(
            records.root().unwrap().line(),
            "done \u{b7} Deployed to 3 regions"
        );

        // The subtree of a cleared id goes with it, the root included only by a clear with no id.
        for body in [
            "state=working:id=build/test",
            "state=working:id=build/test/unit",
            "state=working:id=builder",
        ] {
            records.apply(&report(body).unwrap());
        }
        assert_eq!(records.children().len(), 3);
        records.apply(&report("state=clear:id=build/test").unwrap());
        assert_eq!(
            records.children().len(),
            1,
            "builder is no child of build/test"
        );
        records.apply(&report("state=working:id=build").unwrap());
        assert_eq!(records.children().len(), 2);
        records.apply(&report("state=clear:id=build").unwrap());
        assert_eq!(records.children().len(), 1, "builder is no child of build");
        assert_eq!(records.get("builder").unwrap().state, State::Working);
        assert!(
            records.root().is_some(),
            "a clear with an id keeps the root"
        );
        assert!(records.apply(&report("state=clear").unwrap()));
        assert!(records.is_empty());
        assert!(!records.apply(&report("state=clear").unwrap()));
    }

    #[test]
    fn an_app_is_inherited_from_the_nearest_ancestor() {
        let mut records = Records::new();
        records.apply(&report("state=working:app=root").unwrap());
        records.apply(&report("state=working:id=a").unwrap());
        records.apply(&report("state=working:id=a/b:app=mid").unwrap());
        records.apply(&report("state=working:id=a/b/c").unwrap());
        records.apply(&report("state=working:id=other/x").unwrap());
        assert_eq!(records.get("a").unwrap().app.as_deref(), Some("root"));
        assert_eq!(records.get("a/b").unwrap().app.as_deref(), Some("mid"));
        assert_eq!(records.get("a/b/c").unwrap().app.as_deref(), Some("mid"));
        assert_eq!(records.get("other/x").unwrap().app.as_deref(), Some("root"));
        // A parent that does not exist is skipped, not an error.
        records.apply(&report("state=done:id=ghost/child").unwrap());
        assert_eq!(
            records.get("ghost/child").unwrap().app.as_deref(),
            Some("root")
        );
    }

    #[test]
    fn the_programs_end_keeps_done_and_error_and_a_reset_keeps_nothing() {
        let mut records = Records::new();
        for body in [
            "state=working",
            "state=working:id=a",
            "state=done:id=b",
            "state=error:id=c",
        ] {
            records.apply(&report(body).unwrap());
        }
        assert!(records.end_program());
        assert_eq!(records.len(), 2);
        assert!(records.root().is_none());
        assert_eq!(records.children().len(), 2);
        assert!(!records.end_program());
        assert!(records.reset());
        assert!(records.is_empty());
        assert!(!records.reset());
        records.apply(&report("state=working").unwrap());
        records.apply(&report("state=done:id=kept").unwrap());
        assert!(
            records.observe(&[(0, Event::PromptStart)]),
            "a prompt start ends the program"
        );
        assert_eq!(records.len(), 1, "the done record stays");
        assert_eq!(records.children().len(), 1);
    }

    #[test]
    fn the_least_recently_updated_record_makes_room_past_the_cap() {
        let mut records = Records::new();
        for i in 1..=300 {
            records.apply(&report(&format!("state=working:id=c{i}")).unwrap());
        }
        assert_eq!(records.len(), MAX_RECORDS);
        assert_eq!(records.get("c44"), None);
        assert_eq!(records.get("c45").unwrap().line(), "working");
        // Touched again, so it is no longer the least recently updated.
        records.apply(&report("state=working:id=c45").unwrap());
        records.apply(&report("state=working:id=new").unwrap());
        assert!(records.get("c45").is_some());
        assert_eq!(records.get("c46"), None);
    }

    #[test]
    fn a_records_line_words_the_state_the_kind_and_the_message() {
        let mut record = Record {
            id: None,
            state: State::Blocked,
            kind: Some(Kind::Permission),
            progress: None,
            app: None,
            title: None,
            msg: Some("approve Write: a/b".into()),
        };
        assert_eq!(
            record.line(),
            "blocked: permission \u{b7} approve Write: a/b"
        );
        record.state = State::Working;
        record.kind = Some(Kind::Permission);
        assert_eq!(
            record.line(),
            "working \u{b7} approve Write: a/b",
            "a kind is drawn only on blocked"
        );
        record.kind = None;
        record.msg = Some("  ".into());
        assert_eq!(record.line(), "working", "a blank message is no message");
        record.msg = Some("x".repeat(400));
        let line = record.line();
        assert_eq!(
            line.chars().count(),
            "working \u{b7} ".chars().count() + MAX_LINE_MSG
        );
        assert!(line.ends_with('\u{2026}'));
        assert_eq!(one_line("a  b\n\tc", 10), "a b c");
        assert_eq!(one_line("short", 5), "short");
        assert_eq!(one_line("toolong", 5), "tool\u{2026}");
        assert_eq!(one_line("abc", 0), "\u{2026}");
    }
}
