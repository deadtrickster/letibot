//! The inbox (`alt-w`): what waits on the operator across the whole box, read from head-api's one
//! list (`GET /v1/attention`) and never recomputed here - only head-api sees every daemon's cards
//! (`docs/design/attention-inbox.md`). The read runs on a thread of its own, the way the model
//! check does (`app::reach`), and the loop collects it: the loop never waits on a network round
//! trip. The screen answers nothing: Enter opens the place a row's `target` names, and the card,
//! the room or the board is answered where it always was.

use std::ops::ControlFlow;
use std::sync::mpsc::{Receiver, TryRecvError};
use std::time::Duration;

use super::*;
use letibot_wire::attention::Target;

/// How long an open inbox lets its last read stand before it reads the list again: a card
/// answered at a chat or a blocker answered in the room pane leaves the screen within a breath.
pub(crate) const INBOX_POLL_MS: u64 = 5_000;

/// The list as head-api answers it: the rows, the sources that could not be read, and the clock
/// the ages were counted to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct InboxList {
    pub(crate) items: Vec<InboxItem>,
    pub(crate) errors: Vec<String>,
    pub(crate) as_of_ms: u64,
}

/// One thing waiting on the operator, as the head draws it. The list's `id` and `since_ms` are
/// a client's to diff by; a row shows the age and the place.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct InboxItem {
    pub(crate) kind: String,
    pub(crate) age_ms: Option<u64>,
    pub(crate) title: String,
    pub(crate) body: String,
    pub(crate) from: String,
    pub(crate) target: Target,
}

/// The wire's item and body: the keys the head reads, and a key it does not is ignored. `target`
/// is required - a server that names no place to open is older than this head, and the whole body
/// is refused rather than half a list drawn.
#[derive(serde::Deserialize)]
struct WireItem {
    kind: String,
    #[serde(default)]
    age_ms: Option<u64>,
    #[serde(default)]
    title: String,
    #[serde(default)]
    body: String,
    #[serde(default)]
    from: String,
    target: Target,
}

#[derive(serde::Deserialize)]
struct WireBody {
    items: Vec<WireItem>,
    #[serde(default)]
    errors: Vec<serde_json::Value>,
    #[serde(default)]
    as_of_ms: u64,
}

impl InboxList {
    /// `GET /v1/attention`'s body, read whole - or the sentence saying why not. Never half a list.
    pub(crate) fn parse(body: &str) -> Result<InboxList, String> {
        let v: WireBody = serde_json::from_str(body).map_err(|e| {
            format!("this head-api's list is not the shape this head reads ({e}); is it older?")
        })?;
        Ok(InboxList {
            items: v
                .items
                .into_iter()
                .map(|i| InboxItem {
                    kind: i.kind,
                    age_ms: i.age_ms,
                    title: i.title,
                    body: i.body,
                    from: i.from,
                    target: i.target,
                })
                .collect(),
            errors: v.errors.iter().map(error_line).collect(),
            as_of_ms: v.as_of_ms,
        })
    }
}

/// One `errors` row as a line: `source: why`, with the session when the row names one.
fn error_line(e: &serde_json::Value) -> String {
    let source = e["source"].as_str().unwrap_or("source");
    let why = e["why"].as_str().unwrap_or("");
    match e["session"].as_str() {
        Some(s) if !s.is_empty() => format!("{source}: {why} ({s})"),
        _ => format!("{source}: {why}"),
    }
}

/// Where the list comes from: head-api over HTTP in production, a function a test puts here.
/// The same seam as the reach probe's, so a test answers without a network.
pub(crate) type InboxSource = std::sync::Arc<dyn Fn() -> Result<InboxList, String> + Send + Sync>;

/// The inbox's state: the last read (the list, or why none), the read in flight, where the
/// cursor is and when the next read is due.
pub(crate) struct Inbox {
    pub(crate) read: Option<Result<InboxList, String>>,
    pub(crate) sel: usize,
    pub(crate) stop_rows: Vec<usize>,
    pub(crate) job: Option<Receiver<Result<InboxList, String>>>,
    pub(crate) source: InboxSource,
    /// In `now_ms`: while the screen is up, no read before this.
    pub(crate) next_read_ms: u64,
}

impl Default for Inbox {
    fn default() -> Inbox {
        Inbox {
            read: None,
            sel: 0,
            stop_rows: Vec::new(),
            job: None,
            source: std::sync::Arc::new(head_api_list),
            next_read_ms: 0,
        }
    }
}

/// The production read: head-api's own list, over the address its `head-api.json` names and with
/// that file's operator secret - the same credential `/login chat` presents (`harness`'s
/// `login_chat`), since a terminal on this box has no token line. The secret is never in a
/// sentence: a refusal carries the server's words, never the bearer.
fn head_api_list() -> Result<InboxList, String> {
    let path = letibot_paths::head_api_state()
        .ok_or_else(|| no_server("no data directory, so no head-api.json to read"))?;
    let text = std::fs::read_to_string(&path).map_err(|e| {
        no_server(&format!(
            "no head-api is running on this box: cannot read {} ({e})",
            path.display()
        ))
    })?;
    let v: serde_json::Value = serde_json::from_str(&text).map_err(|e| {
        format!(
            "{}: not JSON ({e}); was it written by letibot-mcp head-api?",
            path.display()
        )
    })?;
    let listen = v["listen"].as_str().unwrap_or("").trim().to_string();
    let secret = v["operator_secret"]
        .as_str()
        .unwrap_or("")
        .trim()
        .to_string();
    if listen.is_empty() || secret.is_empty() {
        return Err(format!(
            "{}: no listen address or operator secret; was it written by letibot-mcp head-api?",
            path.display()
        ));
    }
    let mut endpoint =
        letibot_http::Endpoint::parse(&listen).map_err(|e| format!("{}: {e}", path.display()))?;
    endpoint.connect_timeout = Duration::from_secs(2);
    // The list attaches a head to every asking session and lets a stuck daemon cost its own
    // cards, so one read can take a few seconds and must not be cut short.
    endpoint.read_timeout = Duration::from_secs(10);
    let auth = format!("Bearer {secret}");
    let headers: Vec<(&str, &str)> = vec![
        ("Authorization", auth.as_str()),
        ("Accept", "application/json"),
    ];
    let req = letibot_http::Request::get("/v1/attention").with_headers(&headers);
    let body = letibot_http::send(&endpoint, req).map_err(|e| match e {
        letibot_http::HttpError::Status { code, body, .. } => {
            let said = serde_json::from_str::<serde_json::Value>(&body)
                .ok()
                .and_then(|v| {
                    v.get("error")
                        .and_then(|e| e.get("message").or(Some(e)))
                        .and_then(serde_json::Value::as_str)
                        .map(str::to_string)
                })
                .unwrap_or_else(|| body.trim().chars().take(200).collect());
            if said.is_empty() {
                format!(
                    "the head API at {} answered HTTP {code}",
                    endpoint.authority()
                )
            } else {
                format!(
                    "the head API at {} refused the list: {said}",
                    endpoint.authority()
                )
            }
        }
        e => no_server(&format!(
            "the head API at {} did not answer: {e}",
            endpoint.authority()
        )),
    })?;
    let text = body
        .read_to_string()
        .map_err(|e| format!("{}: the list was cut short: {e}", path.display()))?;
    InboxList::parse(&text)
}

fn no_server(why: &str) -> String {
    format!(
        "{why}. Start it with `letibot-mcp head-api --listen ADDR:PORT --token-file PATH` \
         (docs/remote-control.md)."
    )
}

impl App {
    /// The inbox opened, or brought forward: the list is read now when none stands or the last
    /// one is stale, and again every [`INBOX_POLL_MS`] while the screen is up ([`App::poll_inbox`]).
    pub(crate) fn open_inbox(&mut self) {
        self.inbox_read_if_due();
    }

    fn inbox_due(&self) -> bool {
        self.inbox.job.is_none()
            && (self.inbox.read.is_none() || self.now_ms >= self.inbox.next_read_ms)
    }

    fn inbox_read_if_due(&mut self) {
        if !self.inbox_due() {
            return;
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let source = self.inbox.source.clone();
        let spawned = std::thread::Builder::new()
            .name("tui-inbox".into())
            .spawn(move || {
                let _ = tx.send(source());
            });
        if spawned.is_ok() {
            self.inbox.job = Some(rx);
        }
    }

    /// Collect the read, and read again while the screen is up. Called from the loop
    /// (`Driver::tick`), never from a paint: it never waits.
    pub fn poll_inbox(&mut self) {
        if let Some(rx) = &self.inbox.job {
            match rx.try_recv() {
                Err(TryRecvError::Empty) => return,
                Ok(got) => {
                    self.inbox.job = None;
                    let n = got.as_ref().map_or(0, |l| l.items.len());
                    self.inbox.sel = self.inbox.sel.min(n.saturating_sub(1));
                    self.inbox.read = Some(got);
                    self.inbox.next_read_ms = self.now_ms.saturating_add(INBOX_POLL_MS);
                }
                // A read that died without an answer is not a list: the last one stands and the
                // next read is due on the clock, as after any answer.
                Err(TryRecvError::Disconnected) => {
                    self.inbox.job = None;
                    self.inbox.next_read_ms = self.now_ms.saturating_add(INBOX_POLL_MS);
                }
            }
        }
        if self.is_open(Surface::Inbox) {
            self.inbox_read_if_due();
        }
    }

    /// The pane row the cursor is on, off the record of where each row was drawn.
    pub(crate) fn inbox_row_of(&self) -> usize {
        let at = self
            .inbox
            .sel
            .min(self.inbox.stop_rows.len().saturating_sub(1));
        self.inbox.stop_rows.get(at).copied().unwrap_or(0)
    }

    /// The screen: a row per item, oldest first - the kind, the age, the title, then the body and
    /// who it is from - then a line per source that could not be read, then the clock. The keys
    /// are the bar's, so the pane does not say them twice. With no list yet the screen says it is
    /// being read; with none to be had it says why, never an empty list.
    pub(crate) fn inbox_lines(&mut self, w: usize) -> Vec<String> {
        use rano::agent::pane::{self, PaneLines};
        use rano::render::{Line, Span};
        let mut out = PaneLines::new();
        let mut stops: Vec<usize> = Vec::new();
        let read = self.inbox.read.clone();
        let count = match &read {
            None => "reading the list…".to_string(),
            Some(Ok(list)) => {
                if list.items.len() == 1 {
                    "1 item on this box".to_string()
                } else {
                    format!("{} items on this box", list.items.len())
                }
            }
            Some(Err(_)) => "no list".to_string(),
        };
        out.push(pane::title(format!("waiting on you — {count}")));
        out.blank();
        // Every row is drawn inside `w`: a long title, a long body and a long room name are cut
        // with an ellipsis by the pane, never by the frame's edge (`trim_to`).
        let indent = "    ";
        let room = w.saturating_sub(indent.len());
        match &read {
            None => out.push(pane::faint(format!(
                "{indent}{}",
                trim("the list is being read from this box's head-api", room)
            ))),
            Some(Err(why)) => {
                for line in why.lines() {
                    out.push(pane::faint(format!("{indent}{}", trim(line, room))));
                }
            }
            Some(Ok(list)) => {
                if list.items.is_empty() {
                    out.push(pane::faint(format!(
                        "{indent}{}",
                        trim("nothing on this box is waiting on you", room)
                    )));
                }
                let cursor = self.inbox.sel.min(list.items.len().saturating_sub(1));
                // The ages are padded to the widest of the list: a title that starts at a different
                // column on every row is a column a reader cannot scan.
                let widest = list
                    .items
                    .iter()
                    .map(|i| age(i.age_ms).chars().count())
                    .max()
                    .unwrap_or(1);
                for (i, item) in list.items.iter().enumerate() {
                    let row = out.lines.len();
                    let head = format!(
                        "{} {:<8} {:<w$}  ",
                        pane::mark(i == cursor),
                        item.kind,
                        age(item.age_ms),
                        w = widest,
                    );
                    // The title takes what the row has left after the kind and the age.
                    let title_room = w.saturating_sub(crate::ui::render::visible_width(&head));
                    out.push(Line::new(vec![
                        Span::raw(head),
                        Span::raw(trim(&item.title, title_room)),
                    ]));
                    // The body keeps at least half the line and the room it came from takes the
                    // rest, so a long room name is cut rather than the row running past the pane.
                    let from = if item.from.is_empty() {
                        String::new()
                    } else {
                        format!(" — {}", trim(&item.from, (room / 2).max(12)))
                    };
                    let body_room = room
                        .saturating_sub(crate::ui::render::visible_width(&from))
                        .max(12);
                    out.push(pane::faint(format!(
                        "{indent}{}{from}",
                        trim(&item.body, body_room)
                    )));
                    stops.push(row);
                }
                for e in &list.errors {
                    out.push(pane::faint(format!(
                        "{indent}{}",
                        trim(&format!("could not read {e}"), room)
                    )));
                }
                out.blank();
                out.push(pane::faint(format!(
                    "{indent}{}",
                    trim(&format!("the list as of {}", clock(list.as_of_ms)), room)
                )));
            }
        }
        self.inbox.stop_rows = stops;
        crate::ui::render::text_rows(&out.lines, self.cfg.palette())
    }

    /// Enter: the place the row's `target` names, and the screen closes - unless the place is
    /// another daemon's, which no switch of this head reaches: then the list stays and the notice
    /// line says the command. Nothing is answered here.
    pub(crate) fn inbox_open(&mut self) -> ControlFlow<Option<Action>> {
        let Some(Ok(list)) = self.inbox.read.clone() else {
            return ControlFlow::Break(None);
        };
        let Some(item) = list
            .items
            .get(self.inbox.sel.min(list.items.len().saturating_sub(1)))
            .cloned()
        else {
            return ControlFlow::Break(None);
        };
        let (opens, act) = self.open_target(&item);
        if opens {
            self.close_surface(Surface::Inbox);
        }
        ControlFlow::Break(act)
    }

    /// Where a row opens: `(the screen gives way, what the daemon is asked)`.
    fn open_target(&mut self, item: &InboxItem) -> (bool, Option<Action>) {
        let t = &item.target;
        match t.kind.as_str() {
            "blocker" => {
                let room = t.room.clone().unwrap_or_default();
                self.rooms.sel = Some(crate::app::rooms::Chan::Room(room));
                (true, self.open_surface(Surface::Rooms))
            }
            // The seat's question reaches this session as a relayed card on its line; with none
            // here, the seat's board is where it is read.
            "board" => {
                let seat = t.seat.clone().unwrap_or_default();
                let sid = self.session_id.clone();
                let here = self.away.iter().position(|a| {
                    a.is_board() && a.session_id == sid && a.decision.req_id.contains(&seat)
                });
                match here {
                    Some(i) => {
                        self.bring_back(i);
                        (true, None)
                    }
                    None => (true, self.open_surface(Surface::Todos)),
                }
            }
            // A card, or provider trouble: this session's card comes in front; another session of
            // this daemon is switched to (its snapshot carries the open card); another daemon's is
            // said, with the command that reaches it.
            _ => {
                let session = t.session.clone().unwrap_or_default();
                if session == self.session_id {
                    match &t.card {
                        Some(req) => self.open_card_here(req),
                        None => {
                            self.say("that trouble stands on this session - its status row says it")
                        }
                    }
                    return (true, None);
                }
                if self.sessions.iter().any(|s| s.session_id == session) {
                    return (true, Some(Action::Switch(session)));
                }
                if let Some(row) = self.fleet.iter().find(|r| r.id == session) {
                    self.say(&format!(
                        "that session is another daemon's - `{}`",
                        row.attach_command()
                    ));
                } else {
                    self.say(&format!(
                        "that session is not this daemon's - open it from its folder: `letibot --session {}`",
                        item.model_or(&session)
                    ));
                }
                (false, None)
            }
        }
    }

    /// A card of THIS session, in front: one already open stays; one put away with Esc comes
    /// back with its draft and its mark; a todo row's opens by the row's words.
    fn open_card_here(&mut self, req: &str) {
        if self.open.iter().any(|d| d.req_id == req) {
            return;
        }
        if let Some(i) = self.away.iter().position(|a| a.decision.req_id == req) {
            self.bring_back(i);
            return;
        }
        if let Some(content) = req.strip_prefix(crate::app::todos::TODO_ASK) {
            self.open_operator_ask(Some(content));
            return;
        }
        self.say(
            "that card is no longer in front of this head - the list is read again in a moment",
        );
    }

    /// Put the question put away at `i` back in front, as alt-h does for a board question's:
    /// its draft, its mark and where its keys were.
    fn bring_back(&mut self, i: usize) {
        let a = self.away.remove(i);
        self.card_field = letibot_ui::editor::Editor::new();
        if !a.draft.is_empty() {
            self.card_field.insert(&a.draft);
        }
        let rows = decision_rows(&a.decision);
        self.sel = a.sel.min(rows.saturating_sub(1));
        self.sel_for = a.decision.req_id.clone();
        self.card_focus = true;
        self.card_in_field = rows == 0 || a.in_field;
        self.open.insert(0, a.decision);
    }
}

impl InboxItem {
    /// The session as a person names it on the command line: the model id the list carries in
    /// `from`'s place when the row is a card's, else the session id.
    fn model_or<'a>(&'a self, session: &'a str) -> &'a str {
        if self.from.is_empty() {
            session
        } else {
            &self.from
        }
    }
}

/// A row's own words cut to the room it has, with an ellipsis: the pane cuts its own text, so a
/// long name is never sawn off by the frame's edge.
fn trim(s: &str, room: usize) -> String {
    crate::ui::render::trim_to(s, room)
}

/// An age as a row has room for: `30s`, `2m05s`, `3h12m`, `2d5h`; a row with no moment, `—`.
fn age(ms: Option<u64>) -> String {
    let Some(ms) = ms else {
        return "—".into();
    };
    let s = ms / 1000;
    if s < 60 {
        format!("{s}s")
    } else if s < 3600 {
        format!("{}m{:02}s", s / 60, s % 60)
    } else if s < 86_400 {
        format!("{}h{:02}m", s / 3600, (s % 3600) / 60)
    } else {
        format!("{}d{}h", s / 86_400, (s % 86_400) / 3600)
    }
}

/// The list's clock as a footer has room for: the hour and minute, UTC.
fn clock(at_ms: u64) -> String {
    let secs = at_ms / 1000;
    format!("{:02}:{:02}", (secs / 3600) % 24, (secs / 60) % 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_age_is_as_short_as_a_row_has_room_for() {
        assert_eq!(age(None), "—");
        assert_eq!(age(Some(0)), "0s");
        assert_eq!(age(Some(30_000)), "30s");
        assert_eq!(age(Some(125_000)), "2m05s");
        assert_eq!(age(Some(3 * 3_600_000 + 12 * 60_000)), "3h12m");
        assert_eq!(age(Some(53 * 3_600_000)), "2d5h");
    }
}
