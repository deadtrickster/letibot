//! What the head says outside the frame: desktop notifications, the tab's progress bar,
//! the clipboard, and the images it has uploaded to the terminal.

use super::*;
use letibot_sessionlog::view::TurnState;
use letibot_transcript::TranscriptItem;

impl App {
    /// Tell the head what the terminal speaks, and with it which picture protocol goes with that
    /// (`Features::proto`): one call, so features that say pictures and a protocol that says none
    /// cannot both be set.
    pub fn set_features(&mut self, f: rano::term::Features) {
        if self.features != f {
            self.features = f;
            self.invalidate_history();
        }
        // rano measured the pane once at startup, and that is the pane's first answer here; the
        // head's own poll is what keeps it from being a stale one. Outside a tmux there is no pane
        // to ask, and `None` leaves the two reports alone.
        if f.tmux {
            self.pane_hidden = Some(f.pane_hidden);
        }
        self.set_proto(f.proto);
    }

    /// The tab's progress bar (OSC 9;4): what it should show this tick. Somebody waiting on the
    /// person outranks the model working - a tab that wants you must not look like one that is
    /// merely busy.
    pub fn progress(&self) -> rano::term::Progress {
        use rano::term::Progress;
        // A question card put away is still a question waiting on the person, in THIS session:
        // one put away elsewhere kept this tab on Waiting while nothing on its screen waited.
        let away_here = self.away.iter().any(|a| a.session_id == self.session_id);
        let prompt_away = self.prompt.is_some() && self.prompt_away;
        if !self.open.is_empty() || away_here || prompt_away || self.secret.is_some() {
            return Progress::Waiting;
        }
        if self.turn_busy() {
            return Progress::Busy;
        }
        match self.turn.as_ref().and_then(|t| t.state.as_ref()) {
            Some(TurnState::Failed { .. }) => Progress::Failed,
            _ => Progress::Idle,
        }
    }

    /// What needs the person right now, as counts and ids - compared tick to tick by
    /// [`App::take_notice`], so a notification is an EDGE and never a level.
    pub(crate) fn attention_now(&self) -> Attention {
        // The rows whose card is already up, or put away: both are counted in `asks`, and a row
        // that has one has been said. Only a row nobody opened a card for is the board's to say.
        let carded: Vec<&str> = self
            .open
            .iter()
            .map(|d| d.req_id.as_str())
            .chain(self.away.iter().map(|a| a.decision.req_id.as_str()))
            .filter_map(|id| id.strip_prefix(crate::app::todos::TODO_ASK))
            .collect();
        Attention {
            busy: self.turn_busy(),
            // Put away is still asking: counted here, so bringing a card back is not a new ask
            // and does not notify a second time.
            asks: self
                .open
                .iter()
                .map(|d| d.req_id.clone())
                .chain(self.away.iter().map(|a| a.decision.req_id.clone()))
                .collect(),
            secret: self.secret.as_ref().map(|s| s.req_id.clone()),
            answered: self
                .subagents
                .iter()
                .filter(|s| matches!(s.state.as_str(), "done" | "failed"))
                .map(|s| s.session_id.clone())
                .collect(),
            // A reseat this head already sent is not waiting on the person any more.
            stale: self.reseat.as_ref().is_some_and(|c| !c.asked),
            // A row that waits with no card open: alt-a is the only door to it and nobody
            // away presses it, so the board is the only thing that can tell them.
            board: self
                .operator_asks()
                .into_iter()
                .filter(|a| !carded.contains(&a.content.as_str()))
                .map(|a| (a.content, a.question))
                .collect(),
        }
    }

    /// The desktop notice for what just started needing the person while they are not looking.
    /// An edge apiece: a card, a key or password, a subagent answering, a stale prompt, a row
    /// that started waiting, the turn ending. The snapshot moves every call, so nothing replays -
    /// with one exception: the ask the visibility gate stops is held, so the next tick can tell it
    /// after all. That is also why this and [`App::take_notification`] are never both called on one
    /// tick.
    ///
    /// A notice that names a card carries that card's id and one button, and the button only
    /// brings the card forward - see [`App::notice_arrived`].
    pub fn take_notice(&mut self) -> Option<rano::term::Notice> {
        let now = self.attention_now();
        // Every tick, whether or not anything is sent this tick and whether or not the person is
        // looking: a toast sits on the desktop, not on the screen this head is drawing, so it
        // outlives its question unless this says otherwise.
        self.retire_gone_notices(&now);
        let before = self.attention.replace(now.clone())?;
        let (what, target) = self.attention_edge(&before, &now)?;
        // Away, by whichever report this terminal can give: the focus report, the surface report
        // (mode 2033), or - under tmux, where neither reaches a pane behind another - the pane's
        // own answer about whether a client is showing it. A terminal that has said nothing about
        // itself is read as looked at, the rule that was here before any of the three.
        if !self.features.notify || (self.head_visible() && self.pane_hidden != Some(true)) {
            // A question is not spent on a verdict this head is about to correct. The pane's answer
            // costs a process, so the one in hand can be seconds old, and an ask that landed while
            // it still said "shown" would go unheard: the snapshot goes back for the asks, and the
            // next tick - which may hold the answer that says otherwise - tells it after all. A
            // fact that only TELLS is kept out of this: it is old news by the next tick, and a
            // toast about the turn that ended while the person was watching is a worse thing than
            // one unsent.
            if matches!(target, NoticeTarget::Card(_) | NoticeTarget::BoardRow(_)) {
                self.attention = Some(before);
            }
            return None;
        }
        if !self.notice_budget_allows(!matches!(target, NoticeTarget::Seat)) {
            return None;
        }
        let mut n = rano::term::Notice::new(self.window_title(), what);
        // The terminal's own half of the rule the gate above applies with its focus reports, and a
        // better witness for its own window than this head is. Not under tmux: there the window
        // can be focused while THIS pane sits behind another one, which is exactly the case the
        // head's pane check looks for, and a suppression here would swallow it.
        n.when_unfocused = !self.features.tmux;
        if let Some(key) = target.notice_id() {
            n.id = Some(key);
            // Matched by the id that goes on the WIRE, not the one asked for: what is outside the
            // identifier's set is dropped on the way out, and a reply carries what was given.
            match n.wire_id() {
                Some(id) => {
                    n.report = true;
                    n.buttons = vec![NOTICE_OPEN.to_string()];
                    self.notices.insert(id, target);
                }
                // Nothing to match an answer by, so nothing is asked for: a report nobody can read
                // is a reply into the void.
                None => n.id = None,
            }
        }
        Some(n)
    }

    /// The same edge as one line, for a caller with nothing richer to show. The head does not call
    /// it: it hands the notice to rano, which spells it OSC 9, 777 or 99 for whatever the terminal
    /// speaks, and this is the line OSC 9 has always said.
    pub fn take_notification(&mut self) -> Option<String> {
        let n = self.take_notice()?;
        Some(if n.body.is_empty() {
            n.title
        } else {
            format!("{}: {}", n.title, n.body)
        })
    }

    /// The first thing that started needing the person since the last look, as the words to say
    /// (without the seat's name, which is the notice's title) and the card its answer may bring
    /// up. In the order a person wants them: an ask before a fact, and the board's row before the
    /// turn's ending - a `done` over a waiting row is a screen that says the work finished and
    /// nothing else.
    fn attention_edge(
        &self,
        before: &Attention,
        now: &Attention,
    ) -> Option<(String, NoticeTarget)> {
        if let Some(d) = self
            .open
            .iter()
            .rev()
            .find(|d| !before.asks.contains(&d.req_id))
        {
            // Named for what it is: a model's question and a todo row's ask are not permission.
            let what = if d.req_id.starts_with(crate::app::todos::TODO_ASK) {
                "a todo row asks you"
            } else if d.kind == "question" {
                "question for you"
            } else {
                "permission needed"
            };
            return Some((
                format!("{what} — {}", d.summary),
                NoticeTarget::Card(d.req_id.clone()),
            ));
        }
        if let Some(s) = &self.secret
            && before.secret.as_ref() != Some(&s.req_id)
        {
            let first = s.prompt.lines().next().unwrap_or("").trim();
            // No target: the prompt is already what the screen shows, and a button that opens the
            // open thing is a button that does nothing.
            return Some((first.to_string(), NoticeTarget::Seat));
        }
        if let Some(id) = now
            .answered
            .iter()
            .find(|id| !before.answered.contains(*id))
        {
            return Some((
                format!("subagent {} finished", self.child_label(id)),
                NoticeTarget::Seat,
            ));
        }
        // A stale prompt is a question only this head can put - alt-r reseats, alt-p shows the
        // card - so it says so once, when the fact arrives.
        if now.stale && !before.stale {
            return Some((
                "the prompt is stale — alt-r reseats".to_string(),
                NoticeTarget::Seat,
            ));
        }
        if let Some((content, question)) = now.board.iter().find(|b| !before.board.contains(b)) {
            return Some((
                format!(
                    "a todo row asks you — \"{}\" on `{}`",
                    question.trim(),
                    letibot_sessionlog::event::todo_title(content)
                ),
                NoticeTarget::BoardRow(content.clone()),
            ));
        }
        if before.busy && !now.busy && now.asks.is_empty() && now.secret.is_none() {
            let how = match self.turn.as_ref().and_then(|t| t.state.as_ref()) {
                Some(TurnState::Failed { .. }) => "the turn failed",
                Some(TurnState::Interrupted { .. }) => "the turn was interrupted",
                Some(TurnState::Parked { .. }) => "the turn is parked on a usage limit",
                _ => "done",
            };
            return Some((how.to_string(), NoticeTarget::Seat));
        }
        None
    }

    /// Take off the desktop the notices with nothing left to ask: the card was answered, the row's
    /// question was taken back, the daemon took the ask down. A toast that outlives its question
    /// is a button that opens a card with nothing to answer, and the person presses it once to
    /// find that out.
    fn retire_gone_notices(&mut self, now: &Attention) {
        if self.notices.is_empty() {
            return;
        }
        let gone: Vec<String> = self
            .notices
            .iter()
            .filter(|(_, target)| !target.still_waiting(now))
            .map(|(id, _)| id.clone())
            .collect();
        for id in gone {
            self.notices.remove(&id);
            self.notice_close.push(id);
        }
    }

    /// The ids of notices whose ask is settled, for the head to take off the desktop
    /// (`OSC 99 ; i=<id> ; p=close`).
    pub fn take_notice_dismissals(&mut self) -> Vec<String> {
        std::mem::take(&mut self.notice_close)
    }

    /// What the pane last said about itself: `Some(true)` when tmux reports this pane is not the
    /// one a client is showing. `None` until the head asks, which leaves the two reports alone.
    pub fn set_pane_hidden(&mut self, hidden: Option<bool>) {
        self.pane_hidden = hidden;
    }

    /// Whether to ask the pane where it stands now, and the marking that keeps the question to one
    /// per [`PANE_ASK_MS`]. Called on every tick, before the notice is taken: an ask appearing is
    /// what makes the answer worth a process, and the answer is what the notice's own gate reads.
    pub fn pane_state_due(&mut self) -> bool {
        if !self.wants_pane_state() || self.now_ms < self.pane_ask_ms {
            return false;
        }
        self.pane_ask_ms = self.now_ms.saturating_add(PANE_ASK_MS);
        true
    }

    /// Whether the head should ask the pane where it stands - under tmux only, only where a
    /// notification is wanted at all, and only while something actually waits on the person.
    /// The answer costs a process, and a pane that asks nothing has no notice to spend it on.
    pub fn wants_pane_state(&self) -> bool {
        self.features.notify
            && self.features.tmux
            && (!self.open.is_empty()
                || !self.away.is_empty()
                || self.secret.is_some()
                || !self.attention_now().board.is_empty())
    }

    /// The notices that only TELL spend a token, and the bucket holds [`NOTICE_TOKENS`] with one
    /// back every [`NOTICE_REFILL_MS`]: a seat that finishes eight things in a row should leave
    /// one toast to read rather than eight to dismiss.
    ///
    /// A thing that ASKS spends nothing and is never spaced. It is the case the whole feature is
    /// for, and a head may be asked twice in the same millisecond - the board's row, then its card
    /// - which a gap would eat. The edge already gives one notice per tick.
    fn notice_budget_allows(&mut self, asks: bool) -> bool {
        let back = self.now_ms.saturating_sub(self.notice_refill_ms) / NOTICE_REFILL_MS;
        if back > 0 {
            self.notice_refill_ms += back * NOTICE_REFILL_MS;
            self.notice_tokens = (self.notice_tokens + back as u32).min(NOTICE_TOKENS);
        }
        if !asks && self.notice_tokens == 0 {
            return false;
        }
        if !asks {
            self.notice_tokens -= 1;
        }
        self.notice_last_ms = Some(self.now_ms);
        true
    }

    /// The terminal's answer to one of this head's notices: which one it was, and what the person
    /// did to it.
    ///
    /// It brings the card forward and ANSWERS nothing. The rule here is that a card is answered by
    /// an act ON the card, and a toast cannot carry an ask: its body is a truncated summary, a
    /// newer call can replace the one it was sent for while it still shows, and kitty reports a
    /// button number and our own id and nothing else. A button labelled `Allow` that allowed the
    /// wrong call would be worse than no button, so the one button says `Open` and does only that:
    /// it puts the card under their eyes, where the ask can be read and answered on the card.
    pub(crate) fn notice_arrived(&mut self, id: &str, kind: rano::term::NoticeKind) {
        if matches!(kind, rano::term::NoticeKind::Closed { .. }) {
            // The toast went away; the ask did not. Forgetting the id is all this is - a later
            // answer for an id nobody holds must not be read as a press.
            self.notices.remove(id);
            return;
        }
        match self.notices.get(id) {
            Some(NoticeTarget::Card(req)) => {
                let req = req.clone();
                self.surface_card(&req);
            }
            Some(NoticeTarget::BoardRow(content)) => {
                let content = content.clone();
                self.open_operator_ask(Some(content.as_str()));
            }
            // A notice with no target goes out with no id, so this arm is an answer for something
            // this head never sent. Nothing is openable, and nothing is answered.
            Some(NoticeTarget::Seat) | None => {}
        }
    }

    /// `/copy`: the open ctrl-v window's output, or else the model's last reply, onto the system
    /// clipboard by OSC 52, which works over ssh where the far side's `pbcopy` would fill the wrong
    /// machine's clipboard. A slash verb, because the composer takes every bare letter as typing.
    pub(crate) fn copy_command(&mut self) {
        if !self.features.clipboard {
            self.say(
                "this terminal is not known to take OSC 52, so nothing was copied — \
                 LETIBOT_TERM_FEATURES=clipboard turns it on",
            );
            return;
        }
        let window = self.payload_sel.as_ref().and_then(|id| {
            self.items
                .iter()
                .find(|r| &r.item_id == id)
                .and_then(|r| match r.item.as_ref() {
                    Some(TranscriptItem::ToolResult { payload, .. }) => {
                        Some(("the open output", payload.clone()))
                    }
                    _ => None,
                })
        });
        let found = window.or_else(|| {
            self.items.iter().rev().find_map(|r| match r.item.as_ref() {
                Some(TranscriptItem::Assistant { text, .. }) if !text.trim().is_empty() => {
                    Some(("the last reply", text.clone()))
                }
                _ => None,
            })
        });
        match found {
            Some((what, text)) => {
                let lines = text.lines().count();
                self.clipboard_out = Some(text);
                self.say(&format!("copied {what} — {lines} line(s)"));
            }
            None => self.say("nothing to copy: no output is open and the model has not replied"),
        }
    }

    /// Every PNG a row carries that the terminal does not have yet, queued for upload: each once,
    /// under the id its row draws with. Only rows added since the last look are walked; a list
    /// that shrank (a switch, a resync) is walked again from the top.
    pub(crate) fn queue_image_uploads(&mut self) {
        // The size follows the window: every image already in the terminal is placed again at the
        // box this frame's width gives (a placement command each, no bytes), so the rows the
        // renderers draw match what the terminal fills. A mermaid card's box is the transcript's
        // width, which moves wherever the frame's does, so both numbers are compared.
        let box_cols = rano::term::graphics::image_box(self.cfg.width);
        let cards_cols = crate::ui::transcript::mermaid::card_width(self.cfg.width);
        if (box_cols, cards_cols) != self.images_box {
            self.images_box = (box_cols, cards_cols);
            // A picture the open viewer holds is the viewer's to place: this would put it back at
            // its thumbnail's box under the viewer's own rows, and the viewer fits it to its pane.
            let viewed = self.pictures.held();
            for id in self.images_sent.keys().copied().collect::<Vec<_>>() {
                if viewed.iter().any(|(held, _)| *held == id) {
                    continue;
                }
                if let Some(px) = self.mermaid.picture_px(id) {
                    let place = self.mermaid_card_place(id, px);
                    self.image_uploads.push(place);
                    continue;
                }
                let Some((cols, rows)) = self.thumbnail_cells(id) else {
                    continue;
                };
                let place = rano::term::graphics::image_place(id, cols, rows);
                self.image_uploads.push(self.wrap_picture(&place));
            }
        }
        if self.images_scanned > self.items.len() {
            self.images_scanned = 0;
        }
        let mut scanned = self.images_scanned;
        let mut found: Vec<(u32, Option<u32>, Option<u32>, String)> = Vec::new();
        // A row's thumbnail is drawn from the registry this fills, so the frame it is registered
        // on has to be drawn again - spent after the walk's borrow ends, since the rebuild needs
        // `items`.
        let mut remembered = false;
        for it in &self.items[self.images_scanned..] {
            // A row whose content has not arrived stops the walk and is looked at next frame:
            // `TranscriptAppended` and its content are separate events, so a mark moved past an
            // empty row would never come back for the picture in it.
            let Some(item) = it.item.as_ref() else { break };
            scanned += 1;
            match item {
                TranscriptItem::ToolResult { media: Some(m), .. } if m.mime == "image/png" => {
                    found.push((
                        rano::term::graphics::image_id(&it.item_id),
                        m.width,
                        m.height,
                        m.wire_base64().to_string(),
                    ));
                }
                TranscriptItem::Assistant { text, .. } if text.contains("![") => {
                    for (_, target) in crate::ui::render::markdown_images(text) {
                        let Some(m) = self.read_local_png(&target) else {
                            continue;
                        };
                        let id =
                            rano::term::graphics::image_id(&format!("{}#{target}", it.item_id));
                        crate::ui::render::remember_reply_image(
                            &it.item_id,
                            &target,
                            (id, m.width, m.height),
                        );
                        found.push((id, m.width, m.height, m.wire_base64().to_string()));
                    }
                }
                // A picture the OPERATOR attached: the bytes are already on the row as a `data:`
                // reference, so nothing is read off the disk and no converter runs. The size comes
                // out of the header, which keeps the aspect; the id adds the part's index.
                TranscriptItem::User { parts, .. } => {
                    for (k, p) in parts.iter().enumerate() {
                        let letibot_transcript::UserPart::Image {
                            media_type,
                            data_ref,
                        } = p
                        else {
                            continue;
                        };
                        if media_type != "image/png" {
                            continue;
                        }
                        let id = rano::term::graphics::image_id(&format!(
                            "{}#{}{k}",
                            it.item_id,
                            crate::ui::render::USER_PART
                        ));
                        let (w, h) = letibot_transcript::media::size_of_data_ref(data_ref);
                        // Registered on every walk, because the renderer reads that registry and
                        // not which App filled it: whether the terminal has the BYTES is
                        // `images_sent`'s question, asked below.
                        crate::ui::render::remember_user_image(&it.item_id, k, (id, w, h));
                        remembered = true;
                        found.push((
                            id,
                            w,
                            h,
                            letibot_transcript::media::wire_payload(data_ref).to_string(),
                        ));
                    }
                }
                _ => {}
            }
        }
        self.images_scanned = scanned;
        if remembered {
            self.invalidate_history();
        }
        for (id, w, h, b64) in found {
            if self.images_sent.insert(id, (w, h)).is_none() {
                let Some((cols, rows)) = self.thumbnail_cells(id) else {
                    continue;
                };
                // Wrapped for the multiplexer at the one place every upload passes through
                // (`wrap_picture`): inside tmux a kitty sequence crosses only as a DCS payload with
                // its escapes doubled, and an unwrapped one is swallowed with nothing said.
                let upload = rano::term::graphics::image_upload(id, &b64);
                self.image_uploads.push(self.wrap_picture(&upload));
                let place = rano::term::graphics::image_place(id, cols, rows);
                self.image_uploads.push(self.wrap_picture(&place));
            }
        }
    }

    /// The box the conversation draws image `id` in at this frame's width - the renderer's own
    /// arithmetic (`ui::render::user_picture_box`), read by the upload that first places it, by a
    /// resize that places it again and by the viewer that hands it back.
    pub(crate) fn thumbnail_cells(&self, id: u32) -> Option<(u32, u32)> {
        let (w, h) = *self.images_sent.get(&id)?;
        let box_cols = rano::term::graphics::image_box(self.cfg.width);
        if let Some(px) = self.mermaid.picture_px(id) {
            let card = crate::ui::transcript::mermaid::card(
                px,
                crate::ui::transcript::mermaid::card_width(self.cfg.width),
            );
            return Some((card.cols, card.rows));
        }
        Some(rano::term::graphics::image_cells(w, h, box_cols))
    }

    /// A PNG a reply named, read by the head: absolute, `~/`, or relative to the session's
    /// workspace, at most 16 MiB, and only if its bytes say PNG whatever the name says. `None`
    /// leaves the alt text as the row's only word.
    pub(crate) fn read_local_png(&self, target: &str) -> Option<letibot_transcript::media::Media> {
        let path = if let Some(rest) = target.strip_prefix("~/") {
            std::path::PathBuf::from(std::env::var_os("HOME")?).join(rest)
        } else if target.starts_with('/') {
            std::path::PathBuf::from(target)
        } else {
            std::path::Path::new(&self.wiring.workspace).join(target)
        };
        let meta = std::fs::metadata(&path).ok()?;
        if !meta.is_file() || meta.len() > 16 * 1024 * 1024 {
            return None;
        }
        let bytes = std::fs::read(&path).ok()?;
        letibot_transcript::media::Media::of(&path.to_string_lossy(), &bytes)
            .filter(|m| m.mime == "image/png")
    }

    /// Image uploads for the head to write to the terminal (kitty graphics).
    pub fn take_image_uploads(&mut self) -> Vec<Vec<u8>> {
        std::mem::take(&mut self.image_uploads)
    }

    /// Text the operator asked to copy, for the head to write to the clipboard.
    pub fn take_clipboard(&mut self) -> Option<String> {
        self.clipboard_out.take()
    }

    /// Whether the terminal reported a light background (OSC 11).
    pub fn light_background(&self) -> Option<bool> {
        self.light_background
    }
}

/// See [`App::take_notice`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct Attention {
    pub(crate) busy: bool,
    pub(crate) asks: Vec<String>,
    pub(crate) secret: Option<String>,
    pub(crate) answered: Vec<String>,
    /// A stale prompt is a level, and the edge is it coming true: the card is this head's own and
    /// nothing else tells the person it is waiting.
    pub(crate) stale: bool,
    /// The rows that wait on the person with no card open for them, by their own words and their
    /// question: the card is one door to a row and the board is the other.
    pub(crate) board: Vec<(String, String)>,
}

/// The button every notice that names a card carries: it brings that card to the front, and it is
/// the only word on the toast that is true of every press.
pub(crate) const NOTICE_OPEN: &str = "Open";
/// The notices that only tell - a turn ended, a child answered, a prompt went stale. Six is more
/// than a person reads; the rest are one sentence in another place on the desktop.
pub(crate) const NOTICE_TOKENS: u32 = 6;
/// One of those comes back every ten seconds.
pub(crate) const NOTICE_REFILL_MS: u64 = 10_000;
/// How often the head may ask a tmux pane whether a client is showing it. The question is a
/// process, so it is asked only while something waits on the person - see [`App::pane_state_due`].
pub(crate) const PANE_ASK_MS: u64 = 2_000;

/// What a desktop notice was sent for, and the one thing its answer may do about that.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum NoticeTarget {
    /// A decision card, by its request id: in front, behind another card, or put away.
    Card(String),
    /// A todo row's question with no card open for it, by the row's own content - alt-a's door.
    BoardRow(String),
    /// The seat itself: the notice told them something and no card is behind it, so it goes out
    /// with no id and no button and nothing can be aimed at it.
    Seat,
}

impl NoticeTarget {
    /// The `i=` this notice goes out with, and `None` for one with nothing to bring up. The prefix
    /// says which door the answer comes back through, and keeps a notice of ours from being taken
    /// for one another program sent under the same id.
    ///
    /// A fingerprint, not the id's own words: a todo card's request id is `todo-ask:` plus a row's
    /// prose, and the wire's identifier is capped, so two rows that begin alike would go out under
    /// one id and a press would open the wrong card. Nothing is read off this id - the toast shows
    /// the body, not the id - so all it has to be is unique while the toast is up.
    fn notice_id(&self) -> Option<String> {
        match self {
            NoticeTarget::Card(req) => Some(format!("lbc-{:016x}", fnv(req))),
            NoticeTarget::BoardRow(content) => Some(format!("lbb-{:016x}", fnv(content))),
            NoticeTarget::Seat => None,
        }
    }

    /// Whether this target still waits on the person. A card that was answered and a row whose
    /// question was taken back are both a toast with nothing left to ask.
    fn still_waiting(&self, now: &Attention) -> bool {
        match self {
            NoticeTarget::Card(req) => now.asks.iter().any(|a| a == req),
            NoticeTarget::BoardRow(content) => now.board.iter().any(|(c, _)| c == content),
            NoticeTarget::Seat => false,
        }
    }
}

/// FNV-1a over the whole string. Written out rather than taken from `DefaultHasher` for the same
/// reason `tools`' fingerprint is: this id is matched against a reply that came off a wire, so a
/// hash that changed between two builds of the same head would be a press that matches nothing.
fn fnv(text: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in text.as_bytes() {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}
