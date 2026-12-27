//! The pickers' state: which picker is open, its rows and the selection, and the mode a pick asks
//! for.

use super::*;
use crate::app::sessions_pane::Listed;
use letibot_plugin::pane::Act as RowAct;
use letibot_sessionlog::registry::SessionBrief;

impl App {
    /// Answer the session picker: a row number, or the filter's row under the cursor while the list
    /// is on screen, since the reader sees what Enter takes. Unseen (`/switch`), an ambiguous
    /// prefix is refused with the count: the next prompt lands in whatever was switched to.
    pub(crate) fn pick(&mut self, typed: &str) -> Option<Action> {
        if typed.is_empty() {
            self.close_surface(Surface::Picker);
            return None;
        }
        // The number is the n-th SESSION, the same reading rano's list numbers its rows from - a
        // number that means one thing on the screen and another here is the two-enumerations
        // defect. The prefix search stays over every session, so `3 days of work` is still found.
        let numbered = typed.parse::<usize>().ok().filter(|n| *n >= 1);
        if let Some(n) = numbered
            && let Some(i) = self.session_at_number(n)
        {
            let id = self.sessions[i].session_id.clone();
            return self.switch_to(id);
        }
        if numbered.is_none() && self.focused_surface() == Some(Surface::Picker) {
            self.set_picker_filter(filter_of(typed));
            let rows = self.picker_rows();
            let switches = |r: &&Listed| matches!(r.enter, Some(RowAct::Switch { .. }));
            let row = rows
                .get(self.picker_sel)
                .filter(switches)
                .or_else(|| rows.iter().find(switches));
            if let Some(row) = row
                && let Some(act) = row.enter.clone()
            {
                let id = row.id.clone();
                return self.perform(&id, &act);
            }
        }
        // The rows put out of sight are searched too, and deliberately: an archived session is out
        // of SIGHT and not out of reach, and the daemon takes it back into the list as it opens it.
        let hits: Vec<&SessionBrief> = self
            .sessions
            .iter()
            .chain(self.archived.iter())
            .filter(|s| {
                s.session_id.starts_with(typed)
                    || (!s.title.is_empty()
                        && s.title
                            .to_ascii_lowercase()
                            .contains(&typed.to_ascii_lowercase()))
            })
            .collect();
        match hits.len() {
            1 => {
                let id = hits[0].session_id.clone();
                self.switch_to(id)
            }
            0 => {
                // A number nothing named is answered as a number - the list numbers its
                // sessions, so `no session matches "9"` would read like a naming problem rather
                // than a list that is shorter than what was typed.
                match numbered {
                    Some(n) => {
                        let sessions = self
                            .picker_rows()
                            .iter()
                            .filter(|r| r.number.is_some())
                            .count();
                        self.say(&format!(
                            "there is no session {n} in this list — it numbers its sessions, and \
                             this daemon has {sessions}"
                        ));
                    }
                    None => self.say(&format!(
                        "no session matches {typed:?} — esc closes the list"
                    )),
                }
                None
            }
            n => {
                self.say(&format!(
                    "{n} sessions match {typed:?}; type the number on the left instead"
                ));
                None
            }
        }
    }

    /// A click on the session list: the row under the pointer, and the act of the row it landed
    /// on. A group's line FOLDS, since a group has no session to mark for a later Enter - a click
    /// that only moved the cursor would do nothing. A session's row marks; Enter switches.
    pub(crate) fn click_picker(&mut self, k: usize) {
        self.picker_seat_pending = false;
        self.picker_sel = k;
        let Some(row) = self.picker_row() else {
            return;
        };
        if row.session.is_none()
            && let Some(RowAct::Fold { .. }) = row.enter
        {
            self.perform(&row.id, &RowAct::fold());
        }
    }

    /// Take a submitted line while the mode picker is up: a row number, or a mode name - exact,
    /// or a prefix only one mode shares. Normalization is `Mode::parse`'s own read-only side
    /// (case, `_` and a space fold to `-`), and an exact match wins before prefixes are counted.
    pub(crate) fn pick_mode(&mut self, typed: &str) -> Option<Action> {
        if typed.is_empty() {
            self.pick = None;
            return None;
        }
        let choices = self.mode_choices();
        if choices.is_empty() {
            self.say("this daemon does not send the mode list; use `/mode NAME`");
            return None;
        }
        if let Ok(n) = typed.parse::<usize>()
            && n >= 1
            && n <= choices.len()
        {
            let name = choices[n - 1].clone();
            return self.take_mode(name);
        }
        let norm = |s: &str| s.to_ascii_lowercase().replace(['_', ' '], "-");
        let want = norm(typed);
        if let Some(exact) = choices.iter().find(|c| norm(c) == want) {
            let name = exact.clone();
            return self.take_mode(name);
        }
        let mut hits: Vec<String> = choices
            .iter()
            .filter(|c| norm(c).starts_with(&want))
            .cloned()
            .collect();
        match hits.len() {
            1 => self.take_mode(hits.remove(0)),
            0 => {
                self.say(&format!("no mode matches {typed:?} — esc closes the list"));
                None
            }
            n => {
                self.say(&format!(
                    "{n} modes match {typed:?}; type the number on the left instead"
                ));
                None
            }
        }
    }

    /// The daemon's row for the scope the card is on: the model answering this conversation, or the
    /// one this session's subagents run on. `None` for a daemon that sends neither.
    pub(crate) fn model_scope_row_of(
        &self,
        scope: ModelScope,
    ) -> Option<&letibot_sessionlog::protocol::SettingRow> {
        let key = match scope {
            ModelScope::Conversation => letibot_sessionlog::protocol::MODEL_KEY,
            ModelScope::Subagents => letibot_sessionlog::protocol::SUBAGENT_MODEL_KEY,
        };
        self.settings.iter().find(|r| r.key == key)
    }

    /// Whether the session this head is standing in is a SUBAGENT's own: read off the daemon's list,
    /// which carries the parent edge. A head in a child is looking at that child, and the card says
    /// so - `this conversation` under a child's name would be the same words as its parent's.
    pub(crate) fn in_a_subagent(&self) -> bool {
        self.sessions
            .iter()
            .any(|s| s.session_id == self.session_id && s.parent_session_id.is_some())
    }

    /// What the model card is about, in the card's own words: `this conversation`, `this child`,
    /// `all subagents of <session>`. Composed here and not by the drawing, so the row, the `say` on
    /// Enter and the line sent are one spelling.
    pub(crate) fn model_scope_words(&self) -> String {
        let me = self.session_label(&self.session_id);
        match (self.model_scope, self.in_a_subagent()) {
            (ModelScope::Conversation, false) => "this conversation".to_string(),
            (ModelScope::Conversation, true) => format!("this child, {me}"),
            (ModelScope::Subagents, false) => format!("all subagents of {me}"),
            (ModelScope::Subagents, true) => format!("all subagents of {me} (this child's)"),
        }
    }

    /// The card's scope line: what a model taken here applies to, the key that changes it, and the
    /// verb that owns the STANDING choice - so nobody has to guess where a choice landed.
    pub(crate) fn model_scope_line(&self) -> String {
        // A daemon older than this row has no subagents scope to offer, and the card says so rather
        // than offering a key that would send a flag the daemon refuses.
        let scope = match self.model_scope_row_of(ModelScope::Subagents).is_some() {
            true => self.model_scope_words(),
            false => "this conversation".to_string(),
        };
        format!("applies to: {scope} · tab changes · /default-model is what new sessions start on")
    }

    /// What taking a row DOES, for the scope the card is on: one fact per line, trimmed not wrapped.
    /// The conversation's two lines are [`Pick::Model::consequence`]'s; a scope of children has its
    /// own, because *from the next turn* is not true of a child that is mid-turn elsewhere.
    pub(crate) fn model_consequences(&self) -> Vec<String> {
        match self.model_scope {
            ModelScope::Conversation => Pick::Model
                .consequence()
                .iter()
                .map(|s| (*s).to_string())
                .collect(),
            ModelScope::Subagents => vec![
                "this session's subagents: the running ones are told, and children spawned from now \
                 on START there; a spawn's own `model:` still wins"
                    .to_string(),
                "this conversation is untouched — `/models inherit --subagents` puts the tree's \
                 `[subagents] model` back for the children spawned from then on, and leaves the \
                 running ones where they are"
                    .to_string(),
            ],
        }
    }

    /// What the `← now` mark sits on for the scope the card is on: what answers this conversation,
    /// or what this session's subagents run on - `inherit` when the session has chosen none.
    pub(crate) fn model_scope_current(&self) -> String {
        match self.model_scope {
            ModelScope::Conversation => self.pick_current_of_model(),
            ModelScope::Subagents => self
                .model_scope_row_of(ModelScope::Subagents)
                .map(|r| r.value.clone())
                .unwrap_or_else(|| "inherit".to_string()),
        }
    }

    /// The model row's own current value, which is the daemon's `model` row and not the card's.
    fn pick_current_of_model(&self) -> String {
        let Some(r) = self.model_scope_row_of(ModelScope::Conversation) else {
            return String::new();
        };
        match named_choice(&r.value, &r.choices) {
            Some(c) => c.to_string(),
            None => r.value.clone(),
        }
    }

    /// The `model` row's choices with the facts the daemon sent beside them, in step. A facts
    /// row of a different length is dropped rather than zipped: a misaligned line would give a
    /// model another one's window, which is worse than showing none.
    pub(crate) fn model_choices(&self) -> Vec<(String, String)> {
        let Some(row) = self
            .settings
            .iter()
            .find(|r| r.key == letibot_sessionlog::protocol::MODEL_KEY)
        else {
            return Vec::new();
        };
        let facts = self
            .settings
            .iter()
            .find(|r| r.key == letibot_sessionlog::protocol::MODEL_FACTS_KEY)
            .filter(|f| f.choices.len() == row.choices.len())
            .map(|f| f.choices.as_slice())
            .unwrap_or_default();
        row.choices
            .iter()
            .enumerate()
            .map(|(i, c)| (c.clone(), facts.get(i).cloned().unwrap_or_default()))
            .collect()
    }

    /// Leave the mode picker for the mode the operator chose. The mode the session already runs
    /// under closes the list and says so, the way the session picker answers Enter on its own
    /// row: a round trip to be told what the screen already showed is not worth its flicker.
    pub(crate) fn take_mode(&mut self, name: String) -> Option<Action> {
        self.pick = None;
        if name == self.mode_current() {
            self.say("already that mode");
            return None;
        }
        self.mode_action(name)
    }

    /// The mode row of the daemon's last settings answer, and the two facts
    /// the picker and the config pane both read from it. `None` is a daemon
    /// that has not answered yet, or one older than protocol 18.
    pub(crate) fn mode_row(&self) -> Option<&letibot_sessionlog::protocol::SettingRow> {
        self.settings.iter().find(|r| r.key == "mode")
    }

    /// The mode names, as the daemon spelled them. Empty when it sent none  -
    /// the head keeps no list of its own to fall back on, because a second
    /// copy of a list is a copy that drifts.
    pub(crate) fn mode_choices(&self) -> Vec<String> {
        self.mode_row()
            .map(|r| r.choices.clone())
            .unwrap_or_default()
    }

    /// The settings row the open card is choosing from, or `None` for a setting this head owns:
    /// `Verbosity` and the diff style have no daemon row. One function for the four, because the
    /// choice of row is the only thing that differs - see [`Pick::row_key`].
    pub(crate) fn pick_row(&self) -> Option<&letibot_sessionlog::protocol::SettingRow> {
        let key = self.pick?.row_key()?;
        self.settings.iter().find(|r| r.key == key)
    }

    /// What the open card offers, as values with meanings. A daemon's setting is read from its
    /// own `SettingRow` and its values carry NO sentence - the head does not know what
    /// `automode-edits` means, and a gloss would be writing the other half's documentation.
    pub(crate) fn pick_values(&self) -> Vec<(String, String)> {
        let Some(subject) = self.pick else {
            return Vec::new();
        };
        // The verbosity card is the PROFILE TABLE, not a second list built beside it: a copy
        // drifts, and the copy this replaced was missing a rung, so `/v` could cycle onto a
        // profile the card had no row for. One table, so `Profile::ALL` appears by construction.
        if subject == Pick::Verbosity {
            let mut rows: Vec<(String, String)> = Profile::ALL
                .iter()
                .map(|p| (p.name.to_string(), p.why.to_string()))
                .collect();
            // Then the profiles `leticode.toml` defines, after the head's five, or the file is the
            // only way to reach them. Its `why` is the profile's switch list.
            rows.extend(self.profiles.named().iter().map(|(name, vis)| {
                let shows: Vec<String> = Show::ALL
                    .iter()
                    .filter(|s| vis.shows(**s))
                    .map(|s| format!("{}={}", s.name(), vis.level(*s).as_str()))
                    .collect();
                (
                    name.clone(),
                    format!(
                        "the file's own — {}",
                        if shows.is_empty() {
                            "nothing but the conversation".to_string()
                        } else {
                            shows.join(" ")
                        }
                    ),
                )
            }));
            // And the set in force, when no profile names it: the rows above are the table and the
            // set is runtime state, so a set off the ladder would have no row. Its name is the
            // `custom ...` string `as_str` writes to be typed back, which is what `pick_current` marks.
            if self.profiles.name_of(self.visibility).is_none()
                && self.visibility.profile().is_none()
                && !rows.iter().any(|(v, _)| v == &self.verbosity_name())
            {
                rows.push((
                    self.verbosity_name(),
                    "the set in force — no profile names it, and Enter on this row keeps it"
                        .to_string(),
                ));
            }
            return rows;
        }
        if subject == Pick::Repo {
            return self.repo_rows.clone();
        }
        // The fork card's rows are the conversation's turns: a label a person reads, and the id the
        // head keeps beside it (`take_fork_row` picks by position, so the two cannot drift).
        if subject == Pick::Fork {
            return self
                .fork_rows
                .iter()
                .map(|r| (r.label.clone(), String::new()))
                .collect();
        }
        if !subject.values().is_empty() {
            return subject
                .values()
                .iter()
                .map(|(v, why)| ((*v).to_string(), (*why).to_string()))
                .collect();
        }
        // The model card's own list is built by `App::model_rows`: its rows are models, providers and
        // the headings between them, and a name-and-facts pair cannot say which is which.
        if subject == Pick::Model {
            return Vec::new();
        }
        self.pick_row()
            .map(|r| {
                r.choices
                    .iter()
                    .map(|c| (c.clone(), String::new()))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// What the open card is already on: the profile when the set is one, the set's own
    /// `custom ...` name when it is not - the same name `pick_values` draws a row under, so a
    /// custom set is marked like any other state instead of matching nothing.
    pub(crate) fn pick_current(&self) -> String {
        match self.pick {
            Some(Pick::Verbosity) => self.verbosity_name(),
            Some(Pick::Repo) => self
                .git_pinned
                .as_deref()
                .map(repo_name)
                .unwrap_or_else(|| FOLLOW.to_string()),
            Some(Pick::Diff) => {
                if self.diff_split {
                    "split".into()
                } else {
                    "unified".into()
                }
            }
            // Not a setting: no row is "in force", and a mark on one would read as one.
            Some(Pick::Fork) => String::new(),
            _ => {
                let Some(r) = self.pick_row() else {
                    return String::new();
                };
                match named_choice(&r.value, &r.choices) {
                    Some(c) => c.to_string(),
                    None => r.value.clone(),
                }
            }
        }
    }

    /// Commit the highlighted row. The four subjects differ only here.
    pub(crate) fn take_pick(&mut self, name: String) -> Option<Action> {
        match self.pick {
            // The daemon's two: a mode is a protocol command this head already has, a model
            // is a daemon verb.
            Some(Pick::Mode) => self.take_mode(name),
            Some(Pick::Model) => {
                self.pick = None;
                if self.session_id.is_empty() {
                    self.say("not attached to a session yet");
                    return None;
                }
                // A row this box holds no key behind ASKS rather than switching - left to the daemon
                // the switch came back as a refusal telling the operator to type a command. Only
                // when the daemon NAMED the keyless row: absent means no greening, never no keys.
                if let Some(door) = self.down_door_of(&name) {
                    self.say(&format!(
                        "{door} is down - its server refuses connections; pick another row"
                    ));
                    return None;
                }
                if self.keys_row_present() && !self.choice_ready(&name) {
                    let provider = name.split('/').next().unwrap_or(&name).trim().to_string();
                    self.say(&format!(
                        "no key held for {provider} — paste it below; enter stores it (mode 600) \
                         and takes the row, esc cancels"
                    ));
                    self.key_ask = Some(KeyAsk {
                        choice: name,
                        provider,
                        kind: KeyKind::Provider,
                    });
                    self.key_buf.clear();
                    return None;
                }
                // While a turn is in flight the daemon asks WHEN, through the question door, with
                // each moment's cost on its own row; the card is this Enter's reply. The SCOPE rides
                // on the line, so the daemon knows whose moment it is being asked about.
                let scope = match self.model_scope {
                    ModelScope::Conversation => "",
                    ModelScope::Subagents => " --subagents",
                };
                let whose = self.model_scope_words();
                let line = match self.turn_busy() {
                    true => {
                        self.say(&format!("switching {whose} to {name} — the card asks when"));
                        format!("models {name}{scope} when")
                    }
                    false => {
                        self.say(&format!("switching {whose} to {name}…"));
                        format!("models {name}{scope}")
                    }
                };
                // The switch, then a re-read of the rows it changed - in that order, which
                // the daemon honours, so the header names what answers now rather than what
                // answered a moment ago.
                self.queued.push(Action::Settings);
                // A cloud row taken because the local model could not be reached becomes the
                // default, and the message held for it follows the switch - `app::reach`. Not for a
                // scope of children: that is not this conversation's default and holds no message.
                // Not for a keyless row either, by its door as by its name: `claude/opus5.5` is one.
                let door = name.split('/').next().unwrap_or(&name).trim().to_string();
                if self.model_scope == ModelScope::Conversation
                    && !self
                        .keyless_choices()
                        .iter()
                        .any(|k| k == &name || *k == door)
                {
                    self.took_cloud_row(&name);
                }
                Some(Action::Slash { line })
            }
            // The head's own two are local settings, so taking one is a write to this
            // head's config and not a frame - the same act `/verbosity NAME` and `/diff NAME`
            // perform, through the same function, so a card and a typed word cannot disagree.
            Some(Pick::Verbosity) => {
                self.pick = None;
                self.set_verbosity(&name)
            }
            Some(Pick::Diff) => {
                self.pick = None;
                self.set_diff(&name)
            }
            Some(Pick::Repo) => {
                self.pick = None;
                self.git_pinned = self
                    .git_repos
                    .iter()
                    .find(|r| repo_name(r) == name)
                    .cloned();
                self.git_read.1 = 0;
                self.refresh_git();
                match &self.git_pinned {
                    Some(r) => self.say(&format!("the header shows {}", repo_name(r))),
                    None => self.say("the header follows the work again"),
                }
                None
            }
            // The fork card's row is a place in the conversation, not a value: it is taken by
            // POSITION (`take_fork_row`), and a name that matched two turns would fork at neither.
            Some(Pick::Fork) => self.take_fork_row(),
            None => None,
        }
    }

    /// The mode this session runs under, as one of the daemon's own names - see [`named_choice`].
    /// It cannot be the first whitespace-separated word: `writes allowed` is one name, so that
    /// reading names no choice, and both readers of it fail together.
    pub(crate) fn mode_current(&self) -> String {
        let Some(r) = self.mode_row() else {
            return String::new();
        };
        match named_choice(&r.value, &r.choices) {
            Some(c) => c.to_string(),
            // No row to mark, and the value is returned as it stands: a value naming none of the
            // choices is a real state (a daemon listing fewer modes than it accepts), and the
            // honest render is no mark anywhere rather than one on the wrong row.
            None => r.value.clone(),
        }
    }

    /// Put the open picker's cursor on the current row and mark it unseeded (see
    /// [`App::pick_unseeded`]). One function for the five cards; the model card seeds from its own
    /// rows.
    pub(crate) fn seed_pick(&mut self) {
        let now = self.pick_current();
        self.mode_sel = match self.pick {
            Some(Pick::Model) => {
                let (_, takes) = self.model_rows();
                // The cursor seeds on what is in force for the SCOPE the card is on: the model
                // answering this conversation, or the one this session's subagents run on.
                let now = self.model_scope_current();
                takes.iter().position(|t| t.name() == now).unwrap_or(0)
            }
            // The newest turn is the row a person usually wants, so the card opens at the foot of
            // the list; the cursor still moves, and nothing is taken until Enter.
            Some(Pick::Fork) => self.fork_rows.len().saturating_sub(1),
            _ => self
                .pick_values()
                .iter()
                .position(|(n, _)| *n == now)
                .unwrap_or(0),
        };
        self.pick_unseeded = true;
    }
}

/// What a composer line filters a list by: the line as typed, unless it is empty, a number that
/// names a row, or a `/` or `!` command. What the words then MEAN is `app::query`'s, which folds
/// case itself and passes a `re:` pattern through untouched.
pub(crate) fn filter_of(line: &str) -> String {
    let t = line.trim();
    if t.is_empty() || t.starts_with(['/', '!']) || t.parse::<usize>().is_ok() {
        return String::new();
    }
    t.to_string()
}

impl App {
    /// The session list's filter follows the line the list itself holds while it is in front - the
    /// composer's, which [`App::hold_the_composer_for_the_picker`] emptied of the draft on the way in.
    pub(crate) fn sync_picker_filter(&mut self) {
        let want = match self.focused_surface() {
            Some(Surface::Picker) => filter_of(self.editor.text()),
            _ => String::new(),
        };
        self.set_picker_filter(want);
    }

    /// `ctrl-s` opens the list on an EMPTY search: what the composer holds is the operator's next
    /// message, not a query, so it is held aside and the list's search starts blank.
    pub(crate) fn hold_the_composer_for_the_picker(&mut self) {
        if self.picker_draft.is_some() {
            return;
        }
        self.picker_draft = Some(self.editor.text().to_string());
        self.set_the_composer_line("");
        self.set_picker_filter(String::new());
    }

    /// The list closed: what narrowed it was a query and goes with it, and the draft comes back, so
    /// `ctrl-s` and `esc` cost the operator nothing they had typed.
    pub(crate) fn give_the_composer_back(&mut self) {
        let Some(draft) = self.picker_draft.take() else {
            return;
        };
        self.set_the_composer_line(&draft);
        self.set_picker_filter(String::new());
    }

    /// The composer's line replaced whole. Not [`App::set_composer`], which kills to the end of one
    /// LINE: a draft is several lines and the rest of it would stay behind the empty search.
    pub(crate) fn set_the_composer_line(&mut self, text: &str) {
        self.editor.kill_range(0..self.editor.text().len());
        if !text.is_empty() {
            self.editor.insert(text);
        }
    }

    /// A new filter is a new list, so the cursor starts on its top hit; no filter puts it back on
    /// the session this head is in.
    pub(crate) fn set_picker_filter(&mut self, want: String) {
        if want == self.picker_filter {
            return;
        }
        self.picker_filter = want;
        if !self.is_open(Surface::Picker) {
            return;
        }
        if self.picker_filter.is_empty() {
            self.seat_picker();
            return;
        }
        let rows = self.picker_rows();
        self.picker_seat_pending = false;
        self.picker_sel = rows.iter().position(|r| r.session.is_some()).unwrap_or(0);
    }
}

/// Which setting a card is choosing: two are the daemon's (`Mode`, `Model`), two are this head's
/// own. They share one card because they are one KIND of act, and because a setting with more
/// than two values is chosen from a card - only a true toggle may cycle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pick {
    /// The mode this session runs under - the daemon's names.
    Mode,
    /// What answers this conversation - the daemon's models.
    Model,
    /// How much of the stream reaches the transcript.
    Verbosity,
    /// How a diff is laid out.
    Diff,
    /// Which repository the header follows, in a workspace of several. Opened by a click on the
    /// git field or `/repo`; this head's own setting, and not kept across a restart.
    Repo,
    /// The message to fork this conversation at, chosen from its operator turns. Not a setting: the
    /// rows are the conversation's and taking one sends `/fork`, which is the daemon's verb.
    Fork,
}

impl Pick {
    /// What the card is asking, as its title.
    pub(crate) fn title(self) -> &'static str {
        match self {
            Pick::Mode => "the mode this session runs under",
            Pick::Model => "what answers this conversation",
            Pick::Verbosity => "how much reaches the transcript",
            Pick::Diff => "how a diff is drawn",
            Pick::Repo => "which repository the header follows",
            Pick::Fork => "the message to fork this conversation at",
        }
    }

    /// The settings row the daemon publishes the choices on, or `None` for a setting this
    /// head owns. The daemon's lists are read, never kept - the mistake the `mode` row's
    /// own comment records.
    pub(crate) fn row_key(self) -> Option<&'static str> {
        match self {
            Pick::Mode => Some("mode"),
            Pick::Model => Some("model"),
            Pick::Verbosity | Pick::Diff | Pick::Repo => None,
            Pick::Fork => None,
        }
    }

    /// What the card sets, in the words a cancel names it by: `cancelled — the mode did not change`.
    /// One spelling per setting, because the sentence is read as the answer to "did that take?".
    pub(crate) fn setting(self) -> &'static str {
        match self {
            Pick::Mode => "the mode",
            Pick::Model => "the model",
            Pick::Verbosity => "the verbosity",
            Pick::Diff => "the diff layout",
            Pick::Repo => "the repository the header follows",
            Pick::Fork => "the fork",
        }
    }

    /// What this setting can be, with what each value MEANS: `Terse`, `Normal`, `Loud` are not
    /// self-describing, and the reader is choosing what will be on their screen. The daemon's two
    /// have no sentences here - it renders its choices verbatim, and a gloss would be a guess.
    pub(crate) fn values(self) -> &'static [(&'static str, &'static str)] {
        match self {
            // The daemon's own names arrive at runtime; see `SettingPick::daemon_lists`.
            Pick::Mode | Pick::Model => &[],
            // The head's own two carry their sentences from [`Pick::values`]; the verbosity card is
            // the PROFILE TABLE itself, built in `App::pick_values` rather than listed here, so a
            // profile added to `Profile::ALL` appears there by construction.
            Pick::Verbosity => &[],
            Pick::Diff => DIFF_VALUES,
            // The workspace's own repositories, read when the card opens (`App::pick_values`).
            Pick::Repo => &[],
            // The conversation's own turns, off the rows this head holds - `App::fork_rows`.
            Pick::Fork => &[],
        }
    }

    /// The lines under the list: what taking a row DOES, which differs per subject and is the
    /// difference a reader is most likely to get wrong. A slice and not one line, because the
    /// model card has two facts and this file's rule is one fact per line, trimmed not wrapped.
    pub(crate) fn consequence(self) -> &'static [&'static str] {
        match self {
            Pick::Mode => &[
                "a mode change moves THIS session from its next call, and every later session \
                 in this project.",
            ],
            Pick::Model => &[
                "this conversation only, from the next turn; the transcript and the tools are \
                 untouched",
                "`/default-model NAME` is what new sessions start on · this is not that",
            ],
            // The one that surprises people: the
            // ladder is applied to the whole transcript at once, so a rung takes effect on
            // what is already drawn rather than on what comes next.
            Pick::Verbosity => &[
                "this applies to the WHOLE transcript, already drawn — switch back and the rows \
                 you had hidden are there again.",
            ],
            Pick::Diff => &[
                "every edit card, drawn and future — the excerpt is the same either way; only \
                 the layout changes.",
            ],
            Pick::Repo => &[
                "this head's header only — the session works wherever it works; following picks \
                 the repository of its newest edit or command.",
            ],
            Pick::Fork => &[
                "a new session holds this conversation up to the end of that message's exchange; \
                 this one is unchanged",
            ],
        }
    }
}

/// The repo card's first row: no pin - the header follows the newest edit or command.
pub(crate) const FOLLOW: &str = "follow the work";

/// What the model card's choice is about. The card has always had one scope in it and never said
/// which: a model taken while a head stands in a SUBAGENT applied to that child, and a model taken
/// for a session's children did not exist at all. The word is drawn on the card, so nobody has to
/// guess where a choice landed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum ModelScope {
    /// The conversation in front of you - which IS that child's own session when this head is in one.
    #[default]
    Conversation,
    /// Every subagent of this session: the running ones are told, and the ones spawned later start
    /// on it. `/models NAME --subagents`, and the choice lives on the session's row.
    Subagents,
}

impl ModelScope {
    /// The other one, for the one key the card gives it.
    pub(crate) fn next(self) -> ModelScope {
        match self {
            ModelScope::Conversation => ModelScope::Subagents,
            ModelScope::Subagents => ModelScope::Conversation,
        }
    }
}

/// A repository's name on the card: its folder's.
pub(crate) fn repo_name(p: &std::path::Path) -> String {
    p.file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| p.display().to_string())
}

impl App {
    /// The repo card's rows: following the work, then each repository with its branch and
    /// marks as `git status` reads them - one reading per repository, all at once, when the card
    /// opens (`/repo`); kept in `App::repo_rows` while it is up.
    pub(crate) fn read_repo_rows(&self) -> Vec<(String, String)> {
        let ws = self.wiring.workspace.clone();
        let following = self
            .followed_repo(&ws)
            .map(|r| format!("now {}", repo_name(&r)))
            .unwrap_or_else(|| "nothing to follow yet".into());
        let mut rows = vec![(
            FOLLOW.to_string(),
            format!("the repository of the newest edit or command — {following}"),
        )];
        let readings: Vec<_> = self
            .git_repos
            .iter()
            .map(|r| {
                let r = r.clone();
                std::thread::spawn(move || {
                    crate::gitfield::read_state_at(&r).map(|s| crate::gitfield::git_text(&s))
                })
            })
            .collect();
        for (r, t) in self.git_repos.iter().zip(readings) {
            let state = t
                .join()
                .ok()
                .flatten()
                .unwrap_or_else(|| "not readable".into());
            rows.push((repo_name(r), state));
        }
        rows
    }
}

/// What the diff style means. Unified against side-by-side is the setting; colour versus the
/// `+`/`-` marks is NOT a choice - the marks are drawn in both layouts always, because they carry
/// the meaning and colour only reinforces it. Colour is the terminal's (`RenderConfig::color`).
pub(crate) const DIFF_VALUES: &[(&str, &str)] = &[
    (
        "unified",
        "one column: `-` lines removed, `+` lines added, in order — best on a narrow terminal",
    ),
    (
        "split",
        "two columns: the old text left, the new right, lined up — best when there is width",
    ),
];
