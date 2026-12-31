//! The slash commands: `/verbosity`, `/notes`, `/todo`, a door tool run by the head, and
//! the dispatcher that reads the rest.

use super::*;

/// The verbs `/todo` answers itself: the four that move a row, plus `when`. Everything else goes to the
/// `todo` layer first, because what a new row may be spelled like is a project's policy and the write
/// stays the head's. A verb in the `match` without a word here is handed to the guest.
pub(crate) const OWN_VERBS: [&str; 5] = ["done", "rm", "postpone", "resume", "when"];

/// Is this word one the head answers, rather than one a layer may own?
pub(crate) fn is_own_verb(verb: &str) -> bool {
    OWN_VERBS.contains(&verb)
}

/// The words out of a `command_todo` answer: `Some(content)` when the layer asked for a row, `None` for
/// every other answer. The one act name is the trust boundary, so a layer that answered `run_shell`
/// gets a line nothing happens to.
pub(crate) fn add_todo_words(answer: &serde_json::Value) -> Option<String> {
    if act_name(answer)? != "add_todo" {
        return None;
    }
    let content = answer
        .get("act")?
        .get("args")?
        .get("content")?
        .as_str()?
        .trim();
    (!content.is_empty()).then(|| content.to_string())
}

/// The words out of a `say` act: a sentence on the head's notice row. The second act a `command_`
/// layer may ask for, and the whole of what one that only answers something needs.
fn said_words(answer: &serde_json::Value) -> Option<String> {
    if act_name(answer)? != "say" {
        return None;
    }
    let text = answer
        .get("act")?
        .get("args")?
        .get("text")?
        .as_str()?
        .trim();
    (!text.is_empty()).then(|| text.to_string())
}

/// The act name an answer carries, whatever it is - so the head can say WHICH act it refused
/// instead of leaving the person with a line that did nothing.
fn act_name(answer: &serde_json::Value) -> Option<&str> {
    answer.get("act")?.get("name")?.as_str()
}

impl App {
    /// A fold changes how many lines every cached block renders to, so the history
    /// buffer and every block cache are stale at once.
    pub(crate) fn refold(&mut self) {
        self.invalidate_history();
        self.scroll = 0;
        self.say(&format!(
            "thinking {} · tool output {} · raw tool calls {}",
            fold_word(self.reasoning),
            fold_word(self.tools),
            if self.raw_calls { "shown" } else { "hidden" }
        ));
    }

    /// The one place a mode leaves the head, so the `allow-all` confirmation
    /// cannot be reached by one route and skipped by another. The picker, `/mode
    /// NAME` and the config pane's cycle all end here.
    pub(crate) fn mode_action(&mut self, name: String) -> Option<Action> {
        // The literal, not `Mode::ALLOW_ALL.name`: the head does not link `letibot-tools` and keeps no
        // mode list, and this is the one name it has to recognise.
        if name == "allow-all" {
            // This card is the operator's own, so nothing another head asked for may still
            // be riding it: an answer that carried a stale request id would settle somebody
            // else's question with this person's keystroke.
            self.open_mode_card(name, None);
            return None;
        }
        Some(Action::Mode {
            name,
            consented: false,
        })
    }

    /// Choose the profile `typed` names, a local setting, so nothing is sent anywhere. The one place a
    /// set is set, called by the card, by `/verbosity` and by `/v`, and the word is read by
    /// [`Visibility::parse`], the same function `head.toml` is read with.
    pub(crate) fn set_verbosity(&mut self, typed: &str) -> Option<Action> {
        let t = typed.trim().to_ascii_lowercase();
        let next = if t == "v" || t == "next" {
            // `/v` is the next profile in `Profile::ALL`'s order, and cycling one key's worth is a
            // promise this head made; the new setting only rules out having to cycle to learn the values.
            let at = self
                .visibility
                .profile()
                .and_then(|p| Profile::ALL.iter().position(|q| *q == p))
                .unwrap_or(0);
            Visibility::of(Profile::ALL[(at + 1) % Profile::ALL.len()])
        } else {
            match Visibility::parse_with(typed, &self.profiles) {
                Ok(Change::Set(v)) => v,
                Ok(Change::Switch(s, l)) => self.visibility.with(s, l),
                Err(said) => {
                    self.say(&said);
                    return None;
                }
            }
        };
        // What cannot be drawn is not stored ([`Visibility::undrawable`]): a profile that hides a switch
        // below one it shows puts a word on the status row the screen does not carry, and a profile that
        // changes nothing lies about the screen. The refusal names the switch and the way round it.
        if let Some(s) = next.undrawable() {
            // The sentence names the way round with the remedy first, because `say` trims it to the frame;
            // the ladder turns switches on in order, so only those below the offending one are named.
            const LADDER: [Show; 3] = [Show::Tools, Show::Thinking, Show::System];
            let below = LADDER.iter().position(|l| *l == s).unwrap_or(0);
            let missing: Vec<String> = LADDER[..below]
                .iter()
                .filter(|l| !next.shows(**l))
                .map(|l| format!("`{}`", l.name()))
                .collect();
            // `undrawable` only fires when one of those IS off, so the list is never empty - but
            // the sentence is built to read as a sentence anyway rather than to rely on it.
            let verb = if missing.len() == 1 { "is" } else { "are" };
            self.say(&format!(
                "`/verbosity {}=hidden` undoes it: `{}` {} drawn while {} {} off, and no rung \
                 draws that set — the ladder turns `tools`, `thinking` and `system` on in one \
                 order. Or choose a profile — {}",
                s.name(),
                s.name(),
                "is",
                names(&missing),
                verb,
                Profile::ALL
                    .iter()
                    .map(|p| p.name)
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
            return None;
        }
        let was = self.visibility;
        if next == was {
            // Nothing to do, and the notice would be a sentence about a change that did not
            // happen. (The card's Enter can land on the row already in force.)
            self.pick = None;
            return None;
        }
        self.visibility = next;
        // The body the set names moves with it, through the one writer: a profile saying `tools: folded`
        // sets the fold and not only the word. `hidden` is left alone, since the rows are the rung's business.
        for (show, level) in [
            (Show::Tools, next.level(Show::Tools)),
            (Show::Thinking, next.level(Show::Thinking)),
        ] {
            match level {
                Level::Open => self.set_fold(show, Fold::Open),
                Level::Folded => self.set_fold(show, Fold::Folded),
                Level::Hidden => {}
            }
        }
        self.raw_calls = next.shows(Show::RawCalls);
        // A set that hides rows can hide the one the reader is holding,
        // so the view moves onto its nearest surviving neighbour at the moment of the
        // change, where the fact is known for certain.
        self.reanchor_off_hidden();
        // Whatever was open is closed, because it was open in the other rendering: `payload_sel` names one
        // thing, and the same id means a different thing on either side of a rung, so carrying it across
        // opened a window on a row nobody asked about.
        self.payload_sel = None;
        self.payload_page = 0;
        // The one switch goes with it: a lift names a run under the rendering it was thrown in, and the
        // panel is the lift's only exit, so a lift without one cannot be closed by any key. Through
        // `drop_lift`, so the field has two writers and not three.
        self.drop_lift();
        self.invalidate_history();
        // And it is written down, which is what persisting across restarts asks for: the change and the
        // file are one act from here. `RetiredWrite::Union`, since this says nothing about the retired set.
        let saved = self.save_prefs(RetiredWrite::Union);
        self.say(&if next.hides_the_working() {
            format!(
                "verbosity {} (was {}) — the conversation and the edit cards, and nothing else \
                 the head made. Tool calls, reasoning and head arrivals are HIDDEN, not \
                 dropped: `/verbosity` brings them back and the span you had it on is drawn \
                 again. This applies to the whole transcript, already drawn.{saved}",
                next.as_str(),
                was.as_str()
            )
        } else {
            format!(
                "verbosity {} (was {}) — this applies to the whole transcript, already drawn, \
                 not only to what comes next.{saved}",
                next.as_str(),
                was.as_str()
            )
        });
        None
    }

    /// The one writer of the two folds, so a chord, `/t`, the config pane and a profile all move
    /// the same field. An echo's headline reads this fold rather than keeping a switch of its own.
    pub(crate) fn set_fold(&mut self, show: Show, fold: Fold) {
        match show {
            Show::Tools => self.tools = fold,
            Show::Thinking => self.reasoning = fold,
            Show::Edits | Show::System | Show::RawCalls => {}
        }
    }

    /// Set the diff style by name, or refuse by name. A local setting, in one place so the card's `Enter`
    /// and the typed word cannot disagree.
    pub(crate) fn set_diff(&mut self, typed: &str) -> Option<Action> {
        // `DiffPref::parse` and not a second list: the preference file is shared with the other head, so
        // the spellings a value can arrive in are already a fact of this tree, and a verb with its own
        // list would refuse a value the file accepts.
        let split = match crate::prefs::DiffPref::parse(typed) {
            Some(crate::prefs::DiffPref::Split) => true,
            Some(crate::prefs::DiffPref::Unified) => false,
            None => {
                self.say(&format!(
                    "`{typed}` is not a diff style — the two are {}; `/diff` with nothing after \
                     it shows what each one means",
                    DIFF_VALUES
                        .iter()
                        .map(|(v, _)| *v)
                        .collect::<Vec<_>>()
                        .join(", ")
                ));
                return None;
            }
        };
        if split == self.diff_split {
            self.say(&format!(
                "diff is already {} — nothing changed",
                if split { "split" } else { "unified" }
            ));
            return None;
        }
        self.diff_split = split;
        // The history holds RENDERED rows, and a diff style decides what one of them
        // renders to - so the whole buffer is stale, not just the row that changed. The same
        // invalidation `/think` and `/t` make, for the same reason.
        self.invalidate_history();
        let saved = self.save_prefs(RetiredWrite::Union);
        self.say(&format!(
            "diff {} — every edit card, drawn and future{saved}",
            if split {
                "split (side by side)"
            } else {
                "unified"
            }
        ));
        None
    }

    /// `/theme`, bare: every name this build offers - `auto`, the three it ships, and the reader's
    /// own files - with the one in force marked. A listing and not a picker, because the names are
    /// the whole of it and a card would put the same four words behind a keystroke.
    pub(crate) fn theme_lines(&self) -> Vec<String> {
        let dir = self
            .prefs_path
            .as_deref()
            .map(crate::theme::dir_of)
            .unwrap_or_default();
        let in_force = self.theme_name();
        let asked = self
            .theme_pref
            .as_deref()
            .map(str::trim)
            .filter(|n| !n.is_empty())
            .unwrap_or("terminal");
        let mut out = vec![format!(
            "themes — `/theme NAME` sets one; head.toml names the one this head starts on ({asked})"
        )];
        out.push(String::new());
        for (name, source) in crate::theme::listing(&dir) {
            let now = if name == in_force { "▸" } else { " " };
            let mut row = format!("{now} {name:<10} {}", source.as_str());
            // What `auto` resolved to, said on the row that chose it: the answer a person is
            // looking for when their terminal is light and the screen is not.
            if name == crate::theme::AUTO {
                row.push_str(&format!(" — `{in_force}` here"));
            }
            out.push(row);
        }
        out.push(String::new());
        out.push(
            "a file of the same name in ~/.config/letibot/themes overrides one this build ships"
                .to_string(),
        );
        out
    }

    /// `/theme NAME`: the palette, and the one line of `head.toml` that makes it survive a restart.
    /// A name nothing has is said and not written: `/theme` is the list to read it off.
    pub(crate) fn set_theme(&mut self, typed: &str) -> Option<Action> {
        let name = typed.trim();
        if name.is_empty() {
            self.slash_out = Some(("/theme".to_string(), self.theme_lines()));
            self.push_surface(Surface::Listing);
            return None;
        }
        let dir = self
            .prefs_path
            .as_deref()
            .map(crate::theme::dir_of)
            .unwrap_or_default();
        let known = crate::theme::listing(&dir)
            .into_iter()
            .any(|(n, _)| n == name);
        if !known {
            self.say(&format!(
                "`{name}` is not a theme — {}; `/theme` lists them with the file each one is in",
                crate::theme::shipped()
            ));
            return None;
        }
        let written = match self.prefs_path.clone() {
            Some(path) => match crate::prefs::set_theme(&path, name) {
                Ok(()) => String::new(),
                Err(e) => format!(" (not saved: {e})"),
            },
            None => " (not saved: this head has no head.toml)".to_string(),
        };
        self.theme_pref = Some(name.to_string());
        // The same read the start does, so `/theme` and a restart cannot disagree about what a name
        // means - and so the `color.` lines still ride on top. The NAME is the one just chosen even
        // when the write failed: the palette the reader asked for is what this head draws now.
        let (mut p, said) = match self.prefs_path.clone() {
            Some(path) => crate::prefs::load(&path),
            None => (Default::default(), Vec::new()),
        };
        p.theme = Some(name.to_string());
        let path = self.prefs_path.clone().unwrap_or_default();
        self.apply_theme(&path, &p);
        // Colours changed under every drawn row, and the history holds rendered rows.
        self.invalidate_history();
        let mut trouble: Vec<String> = said;
        trouble.extend(std::mem::take(&mut self.theme_problems));
        let trouble = if trouble.is_empty() {
            String::new()
        } else {
            format!(" · {}", trouble.join(" · "))
        };
        let now = self.theme_name();
        self.say(&format!("theme {now}{written}{trouble}"));
        None
    }

    /// The theme's own name for the status row and the config pane: what is in force, after `auto`
    /// has read the terminal's background.
    pub(crate) fn theme_name(&self) -> String {
        crate::theme::effective(self.theme_pref.as_deref(), self.light_background)
    }

    /// A door verb the person typed, turned into the call the wire wants, or a sentence saying why not.
    /// The head knows only the three facts on the row: which field a bare line fills, what kind it is, and
    /// which fields have defaults. A row with no bare form returns the daemon's own `why_json`.
    pub(crate) fn head_run_call(
        &self,
        tool: &letibot_sessionlog::HeadRunTool,
        line: &str,
    ) -> Result<String, String> {
        let line = line.trim();
        if line.starts_with('{') {
            // Checked for BEING json and for nothing else - the original rule, kept. A line that is
            // not JSON is a typo, so the sentence says that and what to type instead, with the
            // parser's own words as the detail.
            let v: serde_json::Value = serde_json::from_str(line).map_err(|e| {
                format!(
                    "`{}` was given a line that is not JSON ({e}) — type `/{0} {{…}}` with an \
                     object of arguments, or `/{0}` on its own for the card",
                    tool.name
                )
            })?;
            if !v.is_object() {
                return Err(format!(
                    "`{}` takes an object of arguments; `{line}` is a {}",
                    tool.name,
                    match v {
                        serde_json::Value::Array(_) => "list",
                        serde_json::Value::String(_) => "string",
                        serde_json::Value::Number(_) => "number",
                        serde_json::Value::Bool(_) => "boolean",
                        serde_json::Value::Null => "null",
                        serde_json::Value::Object(_) => "object",
                    }
                ));
            }
            return Ok(v.to_string());
        }
        if tool.field.is_empty() {
            return Err(tool.why_json.clone());
        }
        if line.is_empty() {
            return Err(format!(
                "/{} WHAT — this one puts a bare line into `{}` ({})",
                letibot_sessionlog::head_run_verb(&tool.name),
                tool.field,
                tool.kind
            ));
        }
        // The defaults travel with the line, so the object the daemon runs is the one a model's minimal
        // call would have produced; a head that dropped them would be editing the call.
        let mut obj = serde_json::Map::new();
        obj.insert(
            tool.field.clone(),
            serde_json::Value::String(line.to_string()),
        );
        for (k, v) in &tool.defaults {
            obj.insert(k.clone(), serde_json::Value::String(v.clone()));
        }
        Ok(serde_json::Value::Object(obj).to_string())
    }

    /// The providers this box holds a key for, from the daemon's own row. Empty when the row is absent,
    /// which is an older daemon: no greening rather than every row greened. The head cannot keep its own
    /// list, since whether a preset resolves a key is a fact about this box's files.
    pub(crate) fn keyed_providers(&self) -> Vec<String> {
        self.settings
            .iter()
            .find(|r| r.key == letibot_sessionlog::protocol::MODEL_KEYS_KEY)
            .map(|r| {
                r.value
                    .split(',')
                    .map(str::trim)
                    .filter(|v| !v.is_empty())
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default()
    }

    /// The rows that need no credential, from the daemon's own row: `local` and every local model declared
    /// in `providers.toml`. An absent row falls back to `local` alone, which is what this head did before.
    pub(crate) fn keyless_choices(&self) -> Vec<String> {
        self.settings
            .iter()
            .find(|r| r.key == letibot_sessionlog::protocol::MODEL_KEYLESS_KEY)
            .map(|r| {
                r.value
                    .split(',')
                    .map(str::trim)
                    .filter(|v| !v.is_empty())
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_else(|| vec!["local".to_string()])
    }

    /// The self-hosted doors whose server refuses a connection now, from the daemon's own row.
    pub(crate) fn down_doors(&self) -> Vec<String> {
        self.settings
            .iter()
            .find(|r| r.key == letibot_sessionlog::protocol::MODEL_DOWN_KEY)
            .map(|r| {
                r.value
                    .split(',')
                    .map(str::trim)
                    .filter(|v| !v.is_empty())
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default()
    }

    /// The door a picker row names when that door is down: `mia/x` and `mia` both name `mia`.
    pub(crate) fn down_door_of(&self, name: &str) -> Option<String> {
        let first_word = name.split_whitespace().next().unwrap_or(name);
        let door = first_word.split('/').next().unwrap_or(first_word);
        self.down_doors().into_iter().find(|d| d == door)
    }

    /// Whether a picker row is one this box can actually take, so the colour answers *will this work if I
    /// press enter*. Two ways to be ready: a credential this box holds, or no credential wanted at all.
    /// The keyless list comes from the daemon because the daemon is the half that knows.
    pub(crate) fn choice_ready(&self, name: &str) -> bool {
        let name = name.trim();
        // Three ways a row can name its model: `preset/model` (the part before the slash), a declared name
        // whole, or `<name> (<model> at <url>)` where the first word is the name. Splitting that on `/`
        // lands inside the url instead.
        let first_word = name.split_whitespace().next().unwrap_or(name);
        let provider = first_word.split('/').next().unwrap_or(first_word);
        if self.down_door_of(name).is_some() {
            return false;
        }
        let keyless = self.keyless_choices();
        keyless
            .iter()
            .any(|k| k == name || k == first_word || k == provider)
            || self.keyed_providers().iter().any(|k| k == provider)
    }

    /// Did the daemon publish its key row at all? An absent row is an older daemon and reads as no greening,
    /// never as no keys, so an older daemon never finds its switches blocked behind a prompt.
    pub(crate) fn keys_row_present(&self) -> bool {
        self.settings
            .iter()
            .any(|r| r.key == letibot_sessionlog::protocol::MODEL_KEYS_KEY)
    }

    pub(crate) fn command(&mut self, cmd: &str) -> Option<Action> {
        if let Some(taken) = self.secret_on_line(cmd) {
            return taken;
        }
        // The person's own tool call first: a door verb is a tool, and it must be matched against the
        // published list before anything refuses it as an unknown word. Both spellings are accepted and
        // one is offered, so a hyphen is looked up and the tool's own name goes on the wire.
        let (typed_verb, rest) = match cmd.trim().split_once(char::is_whitespace) {
            Some((v, r)) => (v, r),
            None => (cmd.trim(), ""),
        };
        if !typed_verb.is_empty() {
            let tools = self.door_tools();
            let allow = letibot_sessionlog::HEAD_RUN_TOOLS;
            if let Some(tool) = letibot_sessionlog::head_run_tool(typed_verb, &allow)
                .and_then(|name| tools.iter().find(|t| t.name == name))
            {
                return match self.head_run_call(tool, rest) {
                    Ok(arguments) => Some(Action::HeadRun {
                        name: tool.name.clone(),
                        arguments,
                    }),
                    Err(why) => {
                        self.say(&why);
                        None
                    }
                };
            }
        }

        // `/cells MESSAGE`: the message and the screen with it, captured at Enter because a turn takes
        // seconds and the screen meant is the one that was there. Rendered here at this head's size,
        // escapes intact. An operator's mark: `app/feedback.rs`.
        if let Some(a) = self.feedback_command(cmd) {
            return a;
        }
        if let Some(rest) = verb_arg(cmd, "cells") {
            let message = rest.trim().to_string();
            let (w, h) = (self.term_cols, self.screen_rows);
            if w == 0 || h == 0 {
                // Nothing has been drawn yet, so there is nothing to send. Said
                // rather than sending an empty block that reads as a blank screen.
                self.say("nothing has been drawn on this head yet — no cells to send");
                return None;
            }
            let rows = self.screen(w, h);
            let mut text = if message.is_empty() {
                String::new()
            } else {
                format!("{message}\n\n")
            };
            // Delimited rather than introduced by a sentence, so both readers find the edges: the model
            // knows where the words stop and the picture starts, and the head knows which part of its own
            // transcript to fold away.
            text.push_str(&format!(
                "{CELLS_OPEN}{w}x{h} — my terminal exactly as this head drew it, ANSI \
                 escape codes included, so what you are reading IS the rendering and \
                 not a description of it{CELLS_MARK_END}\n"
            ));
            for r in &rows {
                text.push_str(r);
                text.push('\n');
            }
            text.push_str(CELLS_CLOSE);
            text.push('\n');
            self.scroll = 0;
            // The same string that was sent: the pending row is cleared by matching the item the daemon
            // appends, so an abbreviation never matches and the `queued` line never leaves. The screen is
            // taken out at render time instead, which is where that decision belongs.
            self.pending_prompts.push(text.clone());
            return Some(Action::Prompt(Prompt::new(text)));
        }
        if let Some(title) = verb_arg(cmd, "new") {
            self.want_new_session = true;
            self.say("making a session…");
            return Some(Action::NewSession(title.trim().to_string()));
        }
        if cmd == "copy" {
            self.copy_command();
            return None;
        }
        if matches!(cmd, "sessions" | "s") {
            return self.open_surface(Surface::Picker);
        }
        if let Some(id) = cmd.strip_prefix("switch ") {
            return self.pick(id.trim());
        }
        // `/forget` is the destructive sense of removing a session, and it says no: an append-only
        // log whose history can be removed is not one. It points at `/archive`, which is the door that
        // exists. A line starting with `/` cannot be one of the picker's filter letters.
        if let Some(what) = verb_arg(cmd, "forget") {
            self.forget_named(what);
            return None;
        }
        // `/archive [ID]` and `/close [ID]`: the two ways a session stops being in front of you.
        // Archive hides it and keeps it; close only lets go of it. Typed, so asked once - the
        // twice-pressed gesture is `del`, where a stray key is the risk.
        if let Some(what) = verb_arg(cmd, "archive") {
            return self.archive_named(what);
        }
        if let Some(what) = verb_arg(cmd, "close") {
            return self.close_named(what);
        }
        // Renames the session this head is IN and not an arbitrary one: the picker is where another session is on
        // screen, and a `/rename` that could reach a row you were looking at is one typo from renaming the wrong
        // conversation.
        for verb in ["invite", "leave"] {
            if let Some(args) = verb_arg(cmd, verb) {
                return self.room_guest(verb, args);
            }
        }
        if let Some(title) = verb_arg(cmd, "rename") {
            let title = title.trim().to_string();
            if self.session_id.is_empty() {
                self.say("not attached to a session yet");
                return None;
            }
            if title.is_empty() {
                self.say("/rename NAME — or /rename with nothing clears the name");
            }
            return Some(Action::Rename {
                session_id: self.session_id.clone(),
                title,
            });
        }
        if let Some(name) = verb_arg(cmd, "mode") {
            let name = name.trim().to_string();
            if self.session_id.is_empty() {
                self.say("not attached to a session yet");
                return None;
            }
            if name.is_empty() {
                // Bare `/mode` opens the picker rather than printing a list to copy a name out of. The rows come from
                // the daemon's last answer, and asking again is what keeps the `← now` marker honest.
                self.pick = Some(Pick::Mode);
                self.close_surface(Surface::Picker);
                self.close_surface(Surface::Config);
                self.seed_pick();
                return Some(Action::Settings);
            }
            return self.mode_action(name);
        }
        // `/login chat CODE` links a LibreChat account to the head API: the daemon does the
        // linking, but the operator confirms it first, and the card is this head's.
        if let Some(args) = verb_arg(cmd, "login") {
            let words: Vec<&str> = args.split_whitespace().collect();
            if words.first().copied() == Some("chat")
                && words.len() == 2
                && !matches!(words[1], "deny" | "no" | "decline")
            {
                if self.session_id.is_empty() {
                    self.say("not attached to a session yet");
                    return None;
                }
                self.link_ask = Some(LinkAsk {
                    code: words[1].to_string(),
                });
                self.link_ask_at = self.now_ms;
                self.say(&format!(
                    "Link LibreChat account {} to this head's API? y links it, n declines, \
                     esc puts it away",
                    words[1]
                ));
                return None;
            }
        }
        match cmd {
            "quit" | "q" => {
                self.quit = true;
                Some(Action::Quit)
            }
            "resync" => Some(Action::Resync),
            // `/notes` is the disclosures this head has shown, and `/dismiss` is the same action under the word a
            // person types at a wall of red. Both land in `notes_command`, so the two spellings cannot disagree about
            // what retired means.
            _ if verb_arg(cmd, "notes")
                .or_else(|| verb_arg(cmd, "dismiss"))
                .is_some() =>
            {
                let (verb, rest) = if let Some(rest) = verb_arg(cmd, "notes") {
                    ("notes", rest)
                } else {
                    ("dismiss", verb_arg(cmd, "dismiss").unwrap_or(""))
                };
                self.notes_command(verb, rest)
            }
            "help" | "h" | "?" => self.toggle_surface(Surface::Help),
            // Where the bottom border's telemetry went. See `App::stats`.
            "status" | "stats" => {
                // Opening the screen IS the acknowledgement: the `⚠` on the composer's edge is a pointer at these
                // numbers, so going to read them is what clears it, and there is no separate key.
                self.toggle_surface(Surface::Stats)
            }
            "think" | "r" => {
                // The one verb, not a second writer of the fold: `/think`, `ctrl-r`, the config row, a click on the
                // marker's thinking clause and `esc` all ask [`App::flip_thinking`], so none can move a field the
                // others do not.
                self.flip_thinking()
            }
            // `/tools` asks what this conversation can call. It is not a second spelling of `/t`, which
            // already folds tool output and is the key anybody uses for it.
            // With a run open it is that run's rows the verb unfolds, as the rows' own seams say.
            "t" if self.flip_run_tools() => None,
            "t" => {
                // Through the one writer, so this verb, the config pane and a profile cannot end up
                // saying two different things about the tool rows.
                let opening = !self.tools.is_open();
                self.set_fold(Show::Tools, self.tools.flip());
                if opening && !self.payload_window_open() {
                    if let Some(id) = self.newest_folded_assistant() {
                        self.open_payload_window(id);
                    }
                } else if !opening && self.payload_targets_assistant() {
                    self.close_payload_window();
                }
                self.refold();
                None
            }
            // Bare, it opens the card; named, it sets the rung. A setting with more than two values is chosen from a
            // card showing all of them, and cycling makes the reader hold the list in their head.
            _ if verb_arg(cmd, "verbosity").is_some() => {
                let rest = verb_arg(cmd, "verbosity").unwrap_or("").trim().to_string();
                if rest.is_empty() {
                    self.pick = Some(Pick::Verbosity);
                    self.close_surface(Surface::Picker);
                    self.close_surface(Surface::Config);
                    self.seed_pick();
                    return None;
                }
                self.set_verbosity(&rest)
            }
            // `/diff` - the diff layout setting. A refused slash would be
            // the card this setting exists to avoid.
            // `/repo` - the repo card, which a click on the header's git field also opens.
            _ if verb_arg(cmd, "repo").is_some() => {
                self.git_repos = crate::gitfield::repos_in(&self.wiring.workspace);
                self.repo_rows = self.read_repo_rows();
                self.pick = Some(Pick::Repo);
                self.close_surface(Surface::Picker);
                self.close_surface(Surface::Config);
                self.seed_pick();
                None
            }
            // `/fork` alone opens the card over the conversation's turns. `/fork N` is the daemon's
            // and falls through to it: a number is still a way to fork when the card is in the way.
            _ if verb_arg(cmd, "fork").is_some_and(|a| a.trim().is_empty()) => {
                self.open_fork_card()
            }
            _ if verb_arg(cmd, "diff").is_some() => {
                let rest = verb_arg(cmd, "diff").unwrap_or("").trim().to_string();
                if rest.is_empty() {
                    self.pick = Some(Pick::Diff);
                    self.close_surface(Surface::Picker);
                    self.close_surface(Surface::Config);
                    self.seed_pick();
                    return None;
                }
                self.set_diff(&rest)
            }
            // The palette: `/theme` lists every name this build offers and where each one lives,
            // `/theme NAME` sets it and writes the one line of `head.toml` that keeps it.
            _ if verb_arg(cmd, "theme").is_some() => {
                let rest = verb_arg(cmd, "theme").unwrap_or("").trim().to_string();
                self.set_theme(&rest)
            }
            // `/v` keeps meaning the next rung: it is an alias in `HEAD_COMMAND_ALIASES`, deliberately not offered by
            // tab and deliberately still taken, since one key's worth of cycling is a promise this head made.
            "v" => self.set_verbosity("v"),
            // One list on the screen at a time, and the settings asked for on the way in - both
            // in `open_surface`'s arm for `Config`.
            "config" | "settings" => self.toggle_surface(Surface::Config),
            // `/job j23`: a job's output window by its handle - this session's job, or a Claude
            // Code seat's own when a seat's board names it. Bare `/job` is the daemon's listing.
            _ if verb_arg(cmd, "job").is_some() => {
                let rest = verb_arg(cmd, "job").unwrap_or("").to_string();
                self.job_command(&rest)
            }
            // `/jobs` is `ctrl-q`'s other spelling - the same function the chord and a click
            // on the count label run, so the three cannot drift.
            "jobs" => self.toggle_surface(Surface::Jobs),
            // Every question waiting on you, answering none - see `app/waiting.rs`.
            "asks" => {
                self.slash_out = Some(("/asks".to_string(), self.asks_lines()));
                self.push_surface(Surface::Listing);
                None
            }
            // What this session is watching - the monitors the model armed.
            "monitors" => self.toggle_surface(Surface::Monitors),
            // The plugin panes this session has - C3/C4's `pane_` hooks. Bare, it is the
            // list of them by title, and Enter or a click on a row opens it; `/pane NAME` opens
            // one through the same door, asking the daemon for a fresh look as it opens.
            "pane" => {
                self.slash_out = Some(("/pane".to_string(), self.plugin_listing()));
                self.pane_listing = self.plugin_list();
                self.pane_listing_sel = 0;
                self.push_surface(Surface::Listing);
                None
            }
            _ if verb_arg(cmd, "pane").is_some() => {
                let name = verb_arg(cmd, "pane").unwrap_or("").trim().to_string();
                self.open_plugin(&name)
            }
            // `/plugin` lists the layers a person placed with what the book says about each, and `/plugin trust NAME`
            // pins the bytes on disk now. It is the person's door and the `plugin` tool has no such verb.
            "plugin" => {
                self.slash_out = Some(("/plugin".to_string(), self.plugin_trust_listing()));
                self.push_surface(Surface::Listing);
                None
            }
            _ if verb_arg(cmd, "plugin").is_some() => {
                let said = self.trust_plugin(verb_arg(cmd, "plugin").unwrap_or(""));
                self.say(&said);
                None
            }
            // The merge queue, which is not this session's: there is one queue, so the pane asks for the whole thing
            // and the daemon answers with it, scoped to this session's repository unless a word says otherwise.
            "queue" => {
                if !self.is_open(Surface::Queue) {
                    self.queue_stuck_only = false;
                    self.queue_own_only = false;
                    if self.queue_scope != QueueScope::Here {
                        self.queue_scope = QueueScope::Here;
                        self.rescope_queues();
                    }
                }
                self.toggle_surface(Surface::Queue)
            }
            _ if verb_arg(cmd, "queue") == Some("stuck") => self.queue_stuck(),
            _ if verb_arg(cmd, "queue") == Some("builtin") => {
                self.say(
                    "there is no built-in queue pane any more - the `queue` layer draws it, and \
                     `/queue plugin` asks that layer again",
                );
                None
            }
            _ if verb_arg(cmd, "queue") == Some("plugin") => {
                self.say("the queue pane is drawn by the `queue` layer");
                self.queue_drawing_again()
            }
            _ if verb_arg(cmd, "queue") == Some("all") => self.queue_in(QueueScope::All),
            _ if verb_arg(cmd, "queue")
                .is_some_and(|a| a.starts_with('/') && !a.contains(char::is_whitespace)) =>
            {
                let p = verb_arg(cmd, "queue").unwrap_or_default().to_string();
                self.queue_in(QueueScope::Path(p))
            }
            // `/standing` is the standing notes and not `/notes`: the word is the module's own, since `standing_notes`
            // is what the harness reads into the system prompt and the two must not be confused.
            "standing" => self.toggle_surface(Surface::Standing),
            // `/skills` is the box's skills, and `/skills NAME rest` hands one over: the body is the daemon's to
            // inject, since it loads the skill, writes the person's message and runs the turn.
            "skills" => self.toggle_surface(Surface::Skills),
            _ if verb_arg(cmd, "rooms").is_some_and(|a| a.starts_with("sidebar")) => {
                let arg = verb_arg(cmd, "rooms").unwrap_or("");
                self.sidebar_command(arg.trim_start_matches("sidebar"));
                None
            }
            "rooms" => self.toggle_surface(Surface::Rooms),
            // The coordinator's scorecard in full, as of the last poll of an open `/rooms`.
            "signals" => {
                self.say(&self.rooms.signals_report());
                None
            }
            // `/search TEXT` over the channel the room view has selected: the loaded messages, since
            // the ring is the history. `/search` with no text closes it again.
            _ if verb_arg(cmd, "search").is_some() => {
                let rest = verb_arg(cmd, "search").unwrap_or("").to_string();
                if !self.is_open(Surface::Rooms) {
                    self.say("/search works on the room /rooms has open — open it first");
                    return None;
                }
                self.rooms_search(&rest);
                None
            }
            _ if verb_arg(cmd, "dm").is_some() => {
                let rest = verb_arg(cmd, "dm").unwrap_or("").to_string();
                self.rooms_dm(&rest)
            }
            _ if ["pin", "unpin", "react", "unreact"]
                .iter()
                .any(|v| verb_arg(cmd, v).is_some()) =>
            {
                let verb = cmd.split_whitespace().next().unwrap_or("");
                let rest = verb_arg(cmd, verb).unwrap_or("").to_string();
                self.room_mark(verb, &rest)
            }
            _ if verb_arg(cmd, "skills").is_some() => {
                let rest = verb_arg(cmd, "skills").unwrap_or("").trim();
                let (name, then) = match rest.split_once(char::is_whitespace) {
                    Some((n, t)) => (n.trim().to_string(), t.trim().to_string()),
                    None => (rest.to_string(), String::new()),
                };
                if name.is_empty() {
                    self.say("/skills NAME — one of the names the skills pane lists");
                    return None;
                }
                if self.session_id.is_empty() {
                    self.say("not attached to a session yet");
                    return None;
                }
                self.echo_skill_load(&name, &then);
                Some(Action::LoadSkill { name, then })
            }
            // The panes and the promote, reachable as verbs: each had a chord and no word, so a head driven over a
            // pipe and a person who had not learnt the chord could not reach them at all.
            "todos" => self.toggle_surface(Surface::Todos),
            _ if verb_arg(cmd, "todo").is_some() => {
                self.todo_command(verb_arg(cmd, "todo").unwrap_or(""))
            }
            "promote" => self.promote(),
            // `/peek ID` reads one subagent's scrollback into the pane the tree's Enter opens. An id the daemon does
            // not hold is refused by name, since the head keeps no list of subagents to validate against.
            _ if verb_arg(cmd, "peek").is_some() => {
                let id = verb_arg(cmd, "peek").unwrap_or("").trim().to_string();
                if id.is_empty() {
                    self.say("/peek ID — the subagent to read; ctrl-g lists them");
                    return None;
                }
                if self.session_id.is_empty() {
                    self.say("not attached to a session yet");
                    return None;
                }
                self.ask_peek(&id);
                Some(Action::Peek(id))
            }
            // `/resume ID` brings a session that is on disk but not in this daemon back, and goes there: the same two
            // steps `switch_to` takes for a row the picker labels *on disk*.
            _ if verb_arg(cmd, "resume").is_some() => {
                let id = verb_arg(cmd, "resume").unwrap_or("").trim().to_string();
                if id.is_empty() {
                    self.say(
                        "/resume ID — a session on disk that this daemon is not holding; \
                         /sessions lists them",
                    );
                    return None;
                }
                self.want_new_session = true;
                self.say(&format!(
                    "resuming {} from the store…",
                    self.session_label(&id)
                ));
                // And the wait the picker's resume is: `fetching` names the trip, so a refusal ends it
                // naming what was asked for, and the `Hello` that lands it says who opens the session.
                self.wait_for_session(&id, Trip::Store);
                Some(Action::ResumeSession(id))
            }
            "interrupt" | "i" => Some(Action::Interrupt("operator typed /interrupt".into())),
            // The daemon, restarted onto the build on disk with its host jobs kept: `letibot --restart`.
            "restart" => {
                let workspace = self.wiring.workspace.clone();
                if workspace.is_empty() {
                    self.say("not attached to a daemon yet");
                    return None;
                }
                let folding = self.compacting.is_some() || self.compaction_pending.is_some();
                if folding {
                    // The daemon abandons the fold before it commits, so the line stops being true.
                    self.fold_ends();
                }
                let dropped = if folding {
                    "; the compaction was dropped and will rerun on the next turn"
                } else {
                    ""
                };
                self.say(&format!(
                    "restarting the daemon for {workspace}, keeping its host jobs{dropped}. When the new \
                     one answers, this head becomes the head on disk and resumes this session \
                     (the launcher's output is in $TMPDIR/letibot-restart.log)"
                ));
                Some(Action::RestartDaemon { workspace })
            }
            "compact" => {
                // The session this head is in, for the reason `/rename` refuses an arbitrary id: a compaction that
                // could reach a row you were only looking at is one typo from summarising the wrong conversation.
                if self.session_id.is_empty() {
                    self.say("not attached to a session yet");
                    return None;
                }
                // The fork this head is asking for. The daemon announces a
                // manual compaction only when it has finished (`compacted`), so the
                // mark has to be taken here, on the way out.
                self.mark_fork();
                Some(Action::Compact)
            }
            // The tool list is in the prompt and a prompt is fixed for a conversation, so this is the only way a
            // session that opened without a shell ever gets one: summarise, and continue under a prompt built from
            // what is seated now.
            "reseat" | "reseat now" | "reseat keep" | "reseat verbatim" | "reseat summarise"
            | "reseat summarize" => {
                if self.session_id.is_empty() {
                    self.say("not attached to a session yet");
                    return None;
                }
                let summarise = cmd.ends_with("summarise") || cmd.ends_with("summarize");
                // An immediate reseat clears the choice to wait for the fold.
                self.reseat_at_compaction = false;
                // The same mark, for the other fork.
                self.mark_fork();
                if summarise {
                    self.say("re-seating: summarising, so the summary replaces the conversation…");
                } else {
                    self.say(
                        "re-seating: carrying the conversation across as it is. The next \
                         turn re-sends all of it once.",
                    );
                }
                Some(Action::Reseat { summarise })
            }
            other => {
                // The daemon's verbs. The head does not know them and does not
                // need to: the line goes over as typed and the answer comes back
                // on the session log.
                let verb = other.split_whitespace().next().unwrap_or("");
                // Bare `/models` is the menu: with a name after it the line goes to the daemon as typed, which is what
                // `/models X --once` and `/models X --key K` need.
                if matches!(verb, "models" | "model") && other.trim() == verb {
                    // Seeded to what answers now, so Enter on an untouched list
                    // is a no-op - the same courtesy the mode picker pays. One
                    // opener, shared with the unreachable-model check (`app::reach`).
                    if !self.open_model_pick() {
                        return None;
                    }
                    // `Settings` and not the `models` verb: asking the daemon to refresh is right, since a session whose
                    // model moved in another head would draw a stale `← now`, but `/models` with no argument answers with
                    // the whole provider listing.
                    return Some(Action::Settings);
                }
                // A bare `/subagents` is the pane, as bare `/models` is the menu: with a word after it
                // the line is the daemon's cap verb, which is how `/subagents 3` and
                // `/subagents default` reach it at all.
                if verb == "subagents" && other.trim() == verb {
                    return self.toggle_surface(Surface::Subagents);
                }
                if self.session_id.is_empty() {
                    self.say("not attached to a session yet");
                    return None;
                }
                // A line this head has not got is offered to `command_<verb>` before it is the daemon's. A layer
                // that answered it owns it; one that passed leaves the line exactly as it was, and the head keeps no list
                // of the daemon's verbs. The layer is handed the REST of the line, the shape `/todo`'s layer has.
                let rest = other
                    .trim()
                    .strip_prefix(verb)
                    .map(str::trim)
                    .unwrap_or_default();
                if let Some(taken) = self.command_layer(verb, rest) {
                    return taken;
                }
                let mut line = other.trim().to_string();
                if verb == "listen" {
                    line = self.listen_line_with_this(&line);
                }
                Some(Action::Slash { line })
            }
        }
    }

    /// A secret typed on a slash line is never sent: the line leaves the composer history and
    /// `/models X --key` opens the masked card for X. `None` when the line carries no secret flag.
    fn secret_on_line(&mut self, cmd: &str) -> Option<Option<Action>> {
        let words: Vec<&str> = cmd.split_whitespace().collect();
        let flags: &[&str] = match (words.first().copied(), words.get(1).copied()) {
            (Some("models" | "model"), _) => &["--key", "--api-key"],
            (Some("flowy"), Some("login")) => &["--token"],
            _ => return None,
        };
        let at = words.iter().position(|w| {
            flags
                .iter()
                .any(|f| *w == *f || w.strip_prefix(f).is_some_and(|r| r.starts_with('=')))
        })?;
        let inline = words[at].contains('=') || words.get(at + 1).is_some();
        let history: Vec<String> = self
            .editor
            .history()
            .iter()
            .filter(|l| l.trim().trim_start_matches('/').trim() != cmd.trim())
            .cloned()
            .collect();
        self.editor.set_history(history);
        let dropped = if inline {
            "the line was not sent and is not in history. "
        } else {
            ""
        };
        if words[0] == "flowy" {
            // The fabric's token is typed into the SAME masked card a provider's key is: it was the
            // one secret with no card, refused with a flag instead, which left a person holding a
            // token with nowhere to put it. What the operator typed beside the flag - the seat, the
            // address - rides into the card's line, so nothing has to be typed twice.
            let mut kept: Vec<&str> = Vec::new();
            for (i, w) in words.iter().enumerate().skip(2) {
                // The flag itself, and its value when it is a separate word.
                if i == at || (i == at + 1 && !words[at].contains('=')) {
                    continue;
                }
                kept.push(w);
            }
            let rest = match kept.is_empty() {
                true => String::new(),
                false => format!("{} ", kept.join(" ")),
            };
            self.say(&format!(
                "{dropped}paste the flowy token below: enter sends `/flowy login {rest}--token …` \
                 and attaches the seat, esc cancels"
            ));
            self.key_ask = Some(KeyAsk {
                choice: "flowy".to_string(),
                provider: "flowy".to_string(),
                kind: KeyKind::Flowy { rest },
            });
            self.key_buf.clear();
            return Some(None);
        }
        let Some(choice) = words.get(1).filter(|w| !w.starts_with("--")) else {
            self.say(&format!(
                "{dropped}/models PROVIDER --key opens the masked card for that provider's key"
            ));
            return Some(None);
        };
        if self.session_id.is_empty() {
            self.say("not attached to a session yet");
            return Some(None);
        }
        let provider = choice.split('/').next().unwrap_or(choice).to_string();
        self.say(&format!(
            "{dropped}paste the {provider} key below: enter stores it (mode 600) and switches, \
             esc cancels"
        ));
        self.key_ask = Some(KeyAsk {
            choice: choice.to_string(),
            provider,
            kind: KeyKind::Provider,
        });
        self.key_buf.clear();
        Some(None)
    }

    /// `/listen only this`: `this` is the repository the header names, which only the head knows.
    pub(crate) fn listen_line_with_this(&self, line: &str) -> String {
        let here = self.header_workspace();
        let name = std::path::Path::new(&here)
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        line.split_whitespace()
            .map(|w| {
                if w == "this" && !name.is_empty() {
                    name.as_str()
                } else {
                    w
                }
            })
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// `/job j23`: one job's output window in the pane the jobs pane's Enter and a wait chip open,
    /// as a word rather than a click. This session's job when its table names the handle, else a
    /// Claude Code seat's own job when exactly one seat board names it - and a handle two seats
    /// both hold is refused by name rather than guessed, because `j1` is a different job in each.
    /// Anything else - bare `/job`, `/job kill j23`, `/job list` - is the daemon's, as typed.
    pub(crate) fn job_command(&mut self, rest: &str) -> Option<Action> {
        let arg = rest.trim();
        if arg.is_empty() || arg.contains(char::is_whitespace) {
            return Some(Action::Slash {
                line: format!("job {arg}").trim().to_string(),
            });
        }
        if self.session_id.is_empty() {
            self.say("not attached to a session yet");
            return None;
        }
        if let Some(i) = self.jobs.iter().position(|j| j.id == arg) {
            return self.open_job_out(i);
        }
        let seats: Vec<String> = self
            .seat_boards
            .iter()
            .filter(|b| b.jobs.iter().any(|j| j.handle == arg))
            .map(|b| b.seat.clone())
            .collect();
        match seats.as_slice() {
            [seat] => match self.open_seat_job_out(seat, arg) {
                Some(a) => Some(a),
                None => {
                    self.say(&format!(
                        "job {} is not on that seat's board — nothing to open",
                        rano::agent::text::clean_line(arg)
                    ));
                    None
                }
            },
            [] => Some(Action::Slash {
                line: format!("job {arg}"),
            }),
            many => {
                let who: Vec<String> = many.iter().map(|s| self.seat_handle(s)).collect();
                self.say(&format!(
                    "`{}` is on {} seats' boards ({}) — click its chip on the row, which names \
                     the seat",
                    rano::agent::text::clean_line(arg),
                    many.len(),
                    who.join(", ")
                ));
                None
            }
        }
    }

    pub(crate) fn todo_command(&mut self, rest: &str) -> Option<Action> {
        let rest = rest.trim();
        if self.session_id.is_empty() {
            self.say("not attached to a session yet");
            return None;
        }
        let mut mine = self.operator_todos();
        // The state moves this command makes on rows that are not the operator's - see the
        // `postpone|resume` arm below, which is the only verb that can make one. Sent beside the
        // half, in one frame, because both are the board as the operator wants it.
        let mut moved: Vec<letibot_sessionlog::event::TodoState> = Vec::new();
        // `done N` and `rm N` - a number is what the pane prints beside each of these rows.
        let (verb, arg) = match rest.split_once(char::is_whitespace) {
            Some((v, a)) => (v, a.trim()),
            None => (rest, ""),
        };
        // `/todo title:"..." body:"..."` and `/todo buy milk` add a row, and the words are the `todo` layer's to
        // parse: what a new row may be spelled like is a project's policy, and the write stays the head's.
        if !is_own_verb(verb) && !rest.is_empty() {
            let input = serde_json::json!({"line": rest, "feeds": self.command_feeds()});
            let asked = {
                let host = self.plugin_host();
                host.as_ref().map(|h| h.command("todo", &input))
            };
            // A layer that could not answer is said HERE, because this is the moment it was asked: the stack already
            // fell through to the layer below, and `Host::command` kept the sentence for whoever has a screen.
            let broke = self.take_sessions_failure();
            if let Some(answer) = asked.and_then(|r| r.answer) {
                let done = match add_todo_words(&answer) {
                    Some(content) => self.add_operator_row(content, mine, moved),
                    None => {
                        // Said, not swallowed. The line did nothing, and the person who typed it
                        // is owed the reason: a layer may ask only for what its `plugin.toml`
                        // declares, and this head performs exactly one act name.
                        let what = act_name(&answer).unwrap_or("no act at all");
                        let what: String = what.chars().take(40).collect();
                        self.say(&format!(
                            "the `todo` layer answered `{what}`, and this head performs only \
                             `add_todo` — nothing was added"
                        ));
                        None
                    }
                };
                if let Some(why) = broke {
                    self.say(&why);
                }
                return done;
            }
            // The layer passed, so the line is the head's exactly as it was before there was a layer, and the match
            // below answers it. A failure met on the way here is held and not said, since `say` keeps only the last
            // line.
            self.layer_failure = broke;
        }
        match (verb, arg) {
            ("done" | "rm", n) if !n.is_empty() => {
                let Ok(at) = n.parse::<usize>() else {
                    self.say(&format!("`{n}` is not a row number — `/todo` lists yours"));
                    return None;
                };
                if at < 1 || at > mine.len() {
                    self.say(&format!(
                        "there is no row {at} of yours — you have {}",
                        mine.len()
                    ));
                    return None;
                }
                if verb == "rm" {
                    // Struck off and not removed: the row is marked and kept, because everything that was ever created
                    // stays in history and only the person deletes.
                    mine[at - 1].status = letibot_sessionlog::event::TodoStatus::Cancelled;
                    self.say(&format!(
                        "row {at} is struck off — it stays on the board, marked `[c]`, and the \
                         model still sees it; `/todo resume {at}` puts it back"
                    ));
                } else {
                    mine[at - 1].status = letibot_sessionlog::event::TodoStatus::Completed;
                    self.say(&format!("row {at} is done"));
                }
            }
            // `postpone N` and `resume N`: the state the person owns, over the same numbers every other verb uses and
            // over the words of a row that has no number. A row the model wrote had no name any verb could use.
            ("postpone" | "resume", n) if !n.is_empty() => {
                use letibot_sessionlog::event::{TodoBy, TodoState, TodoStatus};
                let set_aside = verb == "postpone";
                let status = if set_aside {
                    TodoStatus::Postponed
                } else {
                    TodoStatus::Pending
                };
                // A NUMBER is one of the operator's own rows - the numbers the pane prints.
                if let Ok(at) = n.parse::<usize>() {
                    if at < 1 || at > mine.len() {
                        self.say(&format!(
                            "there is no row {at} of yours — you have {}",
                            mine.len()
                        ));
                        return None;
                    }
                    mine[at - 1].status = status;
                    if set_aside {
                        self.say(&format!(
                            "row {at} is set aside — it stays on your list and the model still sees \
                             it, and nothing is reminded of it until you lift it with `/todo resume \
                             {at}`"
                        ));
                    } else {
                        self.say(&format!(
                            "row {at} is back in the list — the check may ask about it again"
                        ));
                    }
                    // The optimistic view and the frame are the function's tail: `mine` has moved.
                } else {
                    // Anything else is the row's own WORDS, over the whole board.
                    let want = n.trim();
                    let hit: Option<(String, TodoBy)> = self
                        .todos
                        .iter()
                        .find(|t| t.content.trim() == want)
                        .map(|t| (t.content.clone(), t.by.clone()));
                    // More than one row can say the same words - the halves are separate lists and
                    // nothing stops a model and a person writing the same sentence.
                    let ambiguous = self
                        .todos
                        .iter()
                        .filter(|t| t.content.trim() == want)
                        .count()
                        > 1;
                    let Some((content, by)) = hit else {
                        self.say(&format!(
                            "no row this head knows says `{want}` — open the todos pane (ctrl-t) so \
                             it has read the board, and quote the row's own words exactly; a number \
                             (`/todo postpone N`) is one of YOUR rows"
                        ));
                        return None;
                    };
                    if ambiguous {
                        self.say(&format!(
                            "two rows say `{want}`, so which one moves is not something this can \
                             know — quote the one you mean, or use its number if it is yours"
                        ));
                        return None;
                    }
                    match by {
                        TodoBy::Operator => {
                            if let Some(t) = mine.iter_mut().find(|t| t.content == content) {
                                t.status = status;
                            }
                        }
                        TodoBy::Model => {
                            moved.push(TodoState {
                                content: content.clone(),
                                status,
                            });
                            // Shown at once, the same trust `echo_operator_todos` places: the
                            // write publishes when it lands, and until then the pane draws what was
                            // sent rather than a row that has not moved yet.
                            if let Some(t) = self.todos.iter_mut().find(|t| t.content == content) {
                                t.status = status;
                            }
                        }
                        TodoBy::Parent(who) | TodoBy::Peer(who) => {
                            self.say(&format!(
                                "that row is {who}'s — rows a parent or a driver wrote are theirs \
                                 to retire, and a state set here would be taken back by its next write"
                            ));
                            return None;
                        }
                        // A queue row is the merge queue's and not a state anybody sets: it comes off when that entry's
                        // review is answered, and the daemon replaces the half.
                        TodoBy::Queue => {
                            self.say(
                                "that row is the merge queue's — it is one entry of this daemon's \
                                 review queue, shown on this session's board, and it comes off when \
                                 the entry's review is answered. Nothing here moves it.",
                            );
                            return None;
                        }
                    }
                    if set_aside {
                        self.say(&format!(
                            "`{content}` is set aside — it stays on the board and the model still \
                             sees it, and nothing is reminded of it until you lift it with `/todo \
                             resume`"
                        ));
                    } else {
                        self.say(&format!(
                            "`{content}` is back in the list — the check may ask about it again"
                        ));
                    }
                }
            }
            // `when N JOB`: the condition attached by number, since *job ends and then this* is a todo row conditioned
            // on the job's status.
            ("when", both) => {
                let Some((n, handle)) = both.split_once(char::is_whitespace) else {
                    self.say(
                        "`/todo when N JOB` — a row number and the handle it waits on. \
                         `/todo when N -` takes the condition off.",
                    );
                    return None;
                };
                let (n, handle) = (n.trim(), handle.trim());
                let Ok(at) = n.parse::<usize>() else {
                    self.say(&format!("`{n}` is not a row number — `/todo` lists yours"));
                    return None;
                };
                if at < 1 || at > mine.len() {
                    self.say(&format!(
                        "there is no row {at} of yours — you have {}",
                        mine.len()
                    ));
                    return None;
                }
                if handle == "-" {
                    mine[at - 1].when = None;
                    self.say(&format!("row {at} no longer waits on anything"));
                } else {
                    mine[at - 1].when = Some(letibot_sessionlog::event::TodoCondition::Job {
                        handle: handle.to_string(),
                    });
                    self.say(&format!(
                        "row {at} is due once `{handle}` is not running — a job this daemon has \
                         never heard of counts as ended, which is what a restart looks like."
                    ));
                }
            }
            // Anything else is the text of a new row, including a line that begins with a number or with `done` and no
            // argument, since those are sentences somebody could type. Reached only when no layer answered.
            _ if !rest.is_empty() => return self.add_operator_row(rest.to_string(), mine, moved),
            // Bare `/todo` opens the card, which is the shape `/mode` and `/models` keep: a
            // setting or an act with more than one part is CHOSEN from a card rather than typed
            // blind. The three forms are still there and the card's hint line says where.
            _ => {
                self.open_todo_card();
                return None;
            }
        }
        self.echo_operator_todos(mine.clone());
        Some(Action::SetOperatorTodos { items: mine, moved })
    }

    /// One row on the person's own half of the board: the single door an add goes through, whichever half parsed the
    /// words. Two readers of a `/todo` line now, and a row added by one must be the same act as the other.
    fn add_operator_row(
        &mut self,
        content: String,
        mut mine: Vec<letibot_sessionlog::event::TodoEntry>,
        moved: Vec<letibot_sessionlog::event::TodoState>,
    ) -> Option<Action> {
        // The layer's failure is said LAST, after this row's own sentence, because `say` keeps only the last line:
        // said first, the row overwrites it and a session whose layer is broken adds rows silently.
        let broke = self.layer_failure.take();
        if let Some(why) = row_refusal(&content) {
            self.say(&why);
            if let Some(why) = broke {
                self.say(&why);
            }
            return None;
        }
        mine.push(letibot_sessionlog::event::TodoEntry {
            content,
            status: letibot_sessionlog::event::TodoStatus::Pending,
            by: letibot_sessionlog::event::TodoBy::Operator,
            when: None,
            needs: Vec::new(),
            priority: None,
            raised_by: None,
        });
        self.say(&format!("added to your list — {} row(s)", mine.len()));
        if let Some(why) = broke {
            self.say(&why);
        }
        self.echo_operator_todos(mine.clone());
        Some(Action::SetOperatorTodos { items: mine, moved })
    }

    /// One `/` line the head has not got, offered to `command_<verb>` before the daemon. The outer
    /// `Option` is whether the layer took the line; the inner is what to do, `None` when the head
    /// said why not. A layer that passed, trapped or does not exist gives `None`.
    fn command_layer(&mut self, verb: &str, line: &str) -> Option<Option<Action>> {
        let input = serde_json::json!({
            "v": letibot_plugin::V,
            "verb": verb,
            "line": line,
            "session": &self.session_id,
            "feeds": self.command_feeds(),
        });
        let asked = {
            let host = self.plugin_host();
            host.as_ref().map(|h| h.command(verb, &input))
        };
        // The layer's failure is said HERE, at the moment it was asked: the stack fell through to the layer below, and a
        // person whose layer is broken is owed the sentence rather than a silent fall-through.
        let broke = self.take_sessions_failure();
        let Some(answer) = asked.and_then(|r| r.answer) else {
            if let Some(why) = broke {
                self.say(&why);
            }
            return None;
        };
        if let Some(content) = add_todo_words(&answer) {
            let mine = self.operator_todos();
            self.layer_failure = broke;
            return Some(self.add_operator_row(content, mine, Vec::new()));
        }
        // The other act this head performs: a line said to the person, which is what a verb that
        // only answers something needs. Anything else is named rather than half-performed.
        if let Some(text) = said_words(&answer) {
            if let Some(why) = broke {
                self.say(&why);
            }
            self.say(&text);
            return Some(None);
        }
        if let Some(refusal) = answer.get("refusal").and_then(|r| r.as_str()) {
            self.say(refusal);
            return Some(None);
        }
        let what = act_name(&answer).unwrap_or("no act at all");
        let what: String = what.chars().take(40).collect();
        self.say(&format!(
            "the `{verb}` layer answered `{what}`, and this head performs only `add_todo` and \
             `say` — nothing was done, and the line was not sent to the daemon"
        ));
        Some(None)
    }

    /// What a `command_` layer is handed beside the line: the `feeds` object, as the head reads it.
    ///
    /// A feed is a fact the head ALREADY HOLDS and shows; handing it over adjudicates and grants nothing, so it is a field on the
    /// input. Each shape is written by hand, not `serde_json::to_value` of the head's struct, so a new field is not silently contract:
    ///
    /// ```jsonc
    /// {"todos":      [{"content": "…", "status": "pending", "by": "operator"}],
    ///  "session":    {"id": "s-1793…", "workspace": "/home/dead/Projects/x"},
    ///  "repo_todos": [{"text": "T1 git init", "mark": "[x]", "indent": 4, "item": true}]}
    /// ```
    ///
    /// `todos` is the WHOLE board (model's and operator's halves) in board order, with the wire's words for `status` and `by`.
    /// `session` is where the head stands: the id and folder. `repo_todos` is the workspace's `TODO.md` as the todos pane drew it,
    /// absent (not empty) when the head has not read the file, since `[]` would say the file is empty.
    /// Not here: a row's `when` and `needs`, which no act in `actions` can move.
    fn command_feeds(&self) -> serde_json::Value {
        let todos: Vec<serde_json::Value> = self
            .todos
            .iter()
            .map(|t| {
                serde_json::json!({
                    "content": &t.content,
                    "status": t.status,
                    "by": t.by,
                })
            })
            .collect();
        let mut feeds = serde_json::Map::new();
        feeds.insert("todos".into(), serde_json::Value::Array(todos));
        feeds.insert(
            "session".into(),
            serde_json::json!({
                "id": &self.session_id,
                "workspace": self.workspace_path().to_string_lossy(),
            }),
        );
        if let Some(rows) = &self.repo_todos {
            let rows: Vec<serde_json::Value> = rows
                .iter()
                .map(|r| {
                    serde_json::json!({
                        "text": &r.text,
                        "mark": r.mark.map(|m| m.glyph()),
                        "indent": r.indent,
                        "item": r.item,
                    })
                })
                .collect();
            feeds.insert("repo_todos".into(), serde_json::Value::Array(rows));
        }
        serde_json::Value::Object(feeds)
    }

    /// `/notes`: what this head has shown, and how to retire it. Three verbs in one subject, since nothing listed the
    /// notes, nothing retired one, and a reader who has just retired the wall needs a way back if they were wrong.
    pub(crate) fn notes_command(&mut self, verb: &str, rest: &str) -> Option<Action> {
        // The listing is the moment to find out what the file says: `load_prefs` ran once at startup, so a head up for
        // hours had a `dismissed` that only grew from its own presses, and `/notes` showed a retired note as live.
        self.refresh_retired();
        // `/dismiss` is the same action under the word the operator would type at a
        // red wall; `/notes dismiss` is where it is documented.
        let rest = if verb == "dismiss" && rest.is_empty() {
            "all"
        } else {
            rest
        };
        match rest {
            "" => {
                let lines = self.notes_lines();
                self.slash_out = Some(("/notes".to_string(), lines));
                self.push_surface(Surface::Listing);
                None
            }
            "restore" | "back" | "undismiss" => {
                let back = self.dismissed.len();
                self.dismissed.clear();
                // And the watermark goes with the key set, because it is the same statement: a restore asserts that
                // nothing this head was hiding stays hidden, and leaving the marks up would hide the wall while `/notes`
                // said otherwise.
                self.read_marks.clear();
                self.invalidate_history();
                // `Replace`, and this is the whole of the third item: under a union the save wrote the file's keys
                // straight back, so the dismissal survived on disk while the head believed it had restored.
                let saved = self.save_prefs(RetiredWrite::Replace);
                self.say(&if back == 0 {
                    "nothing was retired, so nothing came back".to_string()
                } else {
                    format!(
                        "{back} retired note(s) back on the screen — the log was never \
                         the thing they were hidden from{saved}"
                    )
                });
                None
            }
            other => {
                // `dismiss` is the word itself: `/notes dismiss` and `/dismiss all`
                // both land here.
                let arg = other.strip_prefix("dismiss").map(str::trim).unwrap_or("");
                // `ctrl-n`'s arm and the one place the watermark is set: all of them is a statement about the reader's
                // reading and not about a list of copies, so it leaves a mark per kind as well as the key set.
                let all = matches!(arg, "" | "all");
                let keys: Vec<String> = match arg {
                    "" | "all" => self.notes.iter().map(|(_, n)| note_key(n)).collect(),
                    n => {
                        let Some(n) = n.parse::<usize>().ok().filter(|k| *k >= 1) else {
                            self.say(&format!(
                                "`{n}` is not a number — `/notes` lists them, and \
                                 `/notes dismiss N` retires the Nth"
                            ));
                            return None;
                        };
                        match self.notes.get(n - 1) {
                            Some((_, note)) => vec![note_key(note)],
                            None => {
                                self.say(&format!(
                                    "there is no note {n} — `/notes` lists the {} this \
                                     head holds",
                                    self.notes.len()
                                ));
                                return None;
                            }
                        }
                    }
                };
                let hidden = self.retire(keys);
                // The mark AFTER the keys, and the order is load-bearing: `retire` answers how many this press newly
                // hid, and a mark set first would have hidden them through `hide_read` and made the answer zero.
                if all {
                    self.mark_read();
                }
                // Nothing to retire means nothing LEFT to retire and not no notes held: a retired note stays in
                // `notes` on purpose, so after a first press the set is all retired rather than empty.
                if all && hidden == 0 {
                    self.say("nothing to retire");
                    return None;
                }
                // Union. A dismissal asserts a key IS retired, and no other head's save
                // is evidence to the contrary - this is the write `merge_retired` exists for.
                let saved = self.save_prefs(RetiredWrite::Union);
                self.say(&format!(
                    "retired {hidden} note(s) — hidden, still counted on /status, and \
                     `/notes` shows them{saved}"
                ));
                None
            }
        }
    }
}

/// Every slash verb, and the catalog id of its one-line help.
///
/// The NAME is not translated - a command is a command in every language, and a translated one is a
/// verb nobody can type - so only the sentence after it comes from the catalog, in
/// `crates/tui/messages/`. A verb's id is `verb.<name>`, with the space in `/reseat summarise`
/// spelled `-`.
pub(crate) const SLASH_COMMANDS: &[(&str, &str)] = &[
    ("new", "verb.new"),
    ("sessions", "verb.sessions"),
    ("switch", "verb.switch"),
    ("forget", "verb.forget"),
    ("archive", "verb.archive"),
    ("close", "verb.close"),
    ("rename", "verb.rename"),
    ("invite", "verb.invite"),
    ("leave", "verb.leave"),
    ("help", "verb.help"),
    ("status", "verb.status"),
    ("think", "verb.think"),
    ("tools", "verb.tools"),
    ("default-model", "verb.default-model"),
    ("verbosity", "verb.verbosity"),
    ("diff", "verb.diff"),
    ("theme", "verb.theme"),
    ("repo", "verb.repo"),
    ("copy", "verb.copy"),
    ("notes", "verb.notes"),
    ("config", "verb.config"),
    ("mode", "verb.mode"),
    ("jobs", "verb.jobs"),
    ("asks", "verb.asks"),
    ("monitors", "verb.monitors"),
    ("pane", "verb.pane"),
    ("plugin", "verb.plugin"),
    ("queue", "verb.queue"),
    // `/skills NAME` hands the body over; the daemon injects it, so the head sends the name and
    // the rest of the line.
    ("skills", "verb.skills"),
    ("rooms", "verb.rooms"),
    ("signals", "verb.signals"),
    ("dm", "verb.dm"),
    ("search", "verb.search"),
    ("pin", "verb.pin"),
    ("unpin", "verb.unpin"),
    ("react", "verb.react"),
    ("unreact", "verb.unreact"),
    ("standing", "verb.standing"),
    // The verbs and the ruling that the table is the union: five of these had a chord and no word, so they were
    // unreachable from a pipe and `/help` had no name for them, and two were implemented and simply not listed.
    ("todos", "verb.todos"),
    ("todo", "verb.todo"),
    ("subagents", "verb.subagents"),
    ("peek", "verb.peek"),
    ("resume", "verb.resume"),
    ("promote", "verb.promote"),
    ("models", "verb.models"),
    ("resync", "verb.resync"),
    ("cells", "verb.cells"),
    ("fb", "verb.fb"),
    ("compact", "verb.compact"),
    ("reseat", "verb.reseat"),
    ("reseat summarise", "verb.reseat-summarise"),
    ("interrupt", "verb.interrupt"),
    ("restart", "verb.restart"),
    ("quit", "verb.quit"),
    // The three this table was missing, and the test below is why they cannot be missed again: `/dismiss` and
    // `/notes` are one action under two words, and two aliases the dispatcher already answered.
    ("dismiss", "verb.dismiss"),
    ("settings", "verb.settings"),
    ("stats", "verb.stats"),
];

/// A verb's one-line help, in the language the head draws in.
pub(crate) fn verb_hint(key: &str) -> String {
    crate::i18n::t(key).to_string()
}

/// Which of a daemon row's `choices` its `value` names - read by the picker's cursor and the card's
/// `← now`. A `value` is a name plus a qualifier:
///
/// ```text
/// value   "writes allowed"                     choice  "writes allowed"
/// value   "allow-all (this box, consented)"     choice  "allow-all"
/// value   "deepseek/deepseek-flash --key …"    choice  "deepseek/deepseek-flash"
/// ```
/// The value itself, else the longest choice it begins with at a whitespace boundary (names contain
/// spaces; `automode-edits` is not `automode`). An unrecognised qualifier marks no row.
pub(crate) fn named_choice<'a>(value: &str, choices: &'a [String]) -> Option<&'a str> {
    choices
        .iter()
        .filter(|c| {
            value.len() > c.len()
                && value.starts_with(c.as_str())
                && value[c.len()..].starts_with(char::is_whitespace)
        })
        .chain(choices.iter().filter(|c| value == c.as_str()))
        .max_by_key(|c| c.len())
        .map(String::as_str)
}

/// A verb and its argument, where the verb has to be the whole word: `strip_prefix("mode")` matches every command
/// that begins with those letters, so `/models` arrived as `/mode` with the argument `ls`.
pub(crate) fn verb_arg<'a>(cmd: &'a str, verb: &str) -> Option<&'a str> {
    let rest = cmd.strip_prefix(verb)?;
    if rest.is_empty() {
        return Some("");
    }
    // A digit or letter here means a longer word, not an argument.
    rest.starts_with(char::is_whitespace).then(|| rest.trim())
}
