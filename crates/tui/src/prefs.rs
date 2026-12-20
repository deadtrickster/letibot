//! The head's own preferences, on disk: `~/.config/letibot/head.toml`, a flat `key = "value"`
//! subset parsed by hand because four keys do not earn a dependency, and a file a person edits with
//! `vi` must survive a comment and a key this build does not know. Unknown lines are kept on write.

use std::path::{Path, PathBuf};

/// How many retired notes one head remembers. A cap on this reader's memory, not on the log: what
/// falls off the end is a dismissal, so it is far above what any session produces rather than
/// tuned to it.
pub const RETIRED_CAP: usize = 512;

/// Everything the head persists. Each field is a runtime-editable row in the
/// config pane; adding one here is adding a row there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeadPrefs {
    /// `split` - two panels - or `unified` always. The toggle is the whole
    /// choice; the width is the renderer's business.
    pub diff: DiffPref,
    /// A new project's starter todos: `false` is off (the default), `true` reads the default
    /// template file beside this file, and a path names another. `app`'s `seed_todos` copies its
    /// items onto the operator's half of the board once per project.
    pub todo_template: TodoTemplate,
    /// The projects that have had their starter todos, as hashed workspace paths - a comma list
    /// like `retired`, because this head has no database. A record and not an empty-list test: a
    /// starter row the operator deletes must not come back.
    pub todo_seed: Vec<String>,
    /// The git field's template: `None` is the shipped default, `Some(t)` the operator's own. A
    /// QUOTED template; `false` for the default, and `true` is refused by name, since it is a
    /// switch's word in a template's place and reading it as anything would be a guess.
    pub git_format: Option<String>,
    /// `open` or `folded`.
    pub thinking: String,
    /// `open` or `folded`.
    pub tools: String,
    /// Show the model's `<function=…>` markup under each call.
    pub raw_calls: bool,
    /// The todos pane has the done group FOLDED: a board whose done rows are the noise is one the
    /// reader wants the same way tomorrow, and a switch that forgets is one they keep re-making.
    /// The KEY on disk stays `todos_hide_done`, because every `head.toml` already carries it.
    pub todos_fold_done: bool,
    /// Which rung of the ladder this head draws at. The one setting the card could change and the
    /// file did not keep, so a reader who chose `conversation` got `normal` on every restart. A
    /// `String` because this module is free of the app's vocabulary: `Visibility::parse` reads it.
    pub verbosity: String,
    /// The notes this reader has retired, by key. One comma-separated value, because a key is built
    /// to contain no comma and no whitespace - `app::note_key` hashes the detail rather than quoting
    /// it - so a warning whose text runs to paragraphs needs no escaping. Oldest first.
    pub retired: Vec<String>,
    /// The theme this head draws with: `themes/NAME.toml` beside this file (`terminal`, or no key,
    /// is the terminal's own palette). `save` does not own it, so a hand-edited theme line survives
    /// the config pane. See `rano::theme`.
    pub theme: Option<String>,
    /// `color.ROLE = "look"` lines, in file order: one role overridden on top of the theme.
    /// Kept as written; `rano::theme::resolve` reads and reports them.
    pub colors: Vec<(String, String)>,
    /// The rooms sidebar's width in columns, as the operator last dragged or keyed it. `None` is
    /// the configured or default width.
    pub rooms_sidebar_width: Option<u16>,
    /// The editor's column width in columns, as the operator last dragged or keyed it. `None` is
    /// half the terminal. Read by `app::editor`'s `editor_fit` and written by its resize.
    pub editor_width: Option<u16>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiffPref {
    Split,
    Unified,
}

/// `todo_template`'s three shapes as one type, so `true` cannot be mistaken for a path called
/// "true": `todo_template = "typo.md"` must not silently mean `on, using the default`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TodoTemplate {
    Off,
    /// The default: `todo-template.md` beside `head.toml`.
    Default,
    Path(String),
}

impl TodoTemplate {
    /// The words the file holds. A path is written quoted like every other value; `true` and
    /// `false` are written bare because they are the words a person types for a switch.
    pub fn as_str(&self) -> String {
        match self {
            TodoTemplate::Off => "false".into(),
            TodoTemplate::Default => "true".into(),
            TodoTemplate::Path(p) => p.clone(),
        }
    }

    pub fn parse(v: &str) -> Option<TodoTemplate> {
        match v.trim() {
            "false" | "no" | "off" => Some(TodoTemplate::Off),
            "true" | "yes" | "on" => Some(TodoTemplate::Default),
            // An empty value is neither off nor a file: it is a line that says nothing, and the
            // reader reports it rather than guessing which side of the switch nothing means.
            "" => None,
            other => Some(TodoTemplate::Path(other.to_string())),
        }
    }
}

impl DiffPref {
    pub fn as_str(self) -> &'static str {
        match self {
            DiffPref::Split => "split",
            DiffPref::Unified => "unified",
        }
    }
    pub fn parse(s: &str) -> Option<DiffPref> {
        match s.trim() {
            "split" | "side-by-side" | "auto" => Some(DiffPref::Split),
            "unified" | "single" => Some(DiffPref::Unified),
            _ => None,
        }
    }
    pub fn flip(self) -> DiffPref {
        match self {
            DiffPref::Split => DiffPref::Unified,
            DiffPref::Unified => DiffPref::Split,
        }
    }
}

impl Default for HeadPrefs {
    fn default() -> Self {
        HeadPrefs {
            diff: DiffPref::Split,
            thinking: "folded".into(),
            tools: "folded".into(),
            raw_calls: false,
            // On: the done group starts folded, and the pane still says how many are there, so
            // nothing is missing on the first look - the count is on the row and the rows are one
            // key away.
            todos_fold_done: true,
            // The rung the head has always started at when nothing said otherwise.
            verbosity: "normal".into(),
            retired: Vec::new(),
            todo_template: TodoTemplate::Off,
            todo_seed: Vec::new(),
            git_format: None,
            theme: None,
            colors: Vec::new(),
            rooms_sidebar_width: None,
            editor_width: None,
        }
    }
}

/// The `leticode.toml` levels this process reads: the user's file, then the nearest project file
/// over it, key by key. `[warnings]`, `[keys]` and `[verbosity.<name>]` are resolved in `app`. A
/// file that will not parse is a problem, never a head that will not start.
pub fn leticode(workspace: &str) -> (leticode_config::LeticodeConfig, Vec<String>) {
    let mut problems = Vec::new();
    let user = match leticode_config::load_user() {
        Ok(u) => {
            // A section this build skipped is a problem the head says once, like a refusal.
            problems.extend(u.skipped_sections.iter().cloned());
            u
        }
        Err(why) => {
            problems.push(format!("leticode.toml (user): {why}"));
            leticode_config::LeticodeConfig::default()
        }
    };
    // A workspace that is not there is the absent-file case: this head is not seated in a
    // project, so only the box's own file can say anything to it.
    let project = match workspace.trim() {
        "" => leticode_config::LeticodeConfig::default(),
        ws => match leticode_config::LeticodeConfig::discover(Path::new(ws)) {
            // The user file is one file, not two: a workspace under `~/.config/letibot` would
            // otherwise read the box's own level a second time and call it the project's.
            Some(path) if Some(&path) == user.path.as_ref() => {
                leticode_config::LeticodeConfig::default()
            }
            None => leticode_config::LeticodeConfig::default(),
            Some(path) => match leticode_config::LeticodeConfig::load(&path) {
                Ok(p) => p,
                Err(why) => {
                    problems.push(format!("leticode.toml: {why}"));
                    leticode_config::LeticodeConfig::default()
                }
            },
        },
    };
    (user.overridden_by(&project), problems)
}

/// `$XDG_CONFIG_HOME/letibot/head.toml`, or `~/.config/letibot/head.toml`. `None` when neither is
/// set, so the head says it has nowhere to write rather than writing into the working directory.
/// The directory is `letibot_plugins::paths`', so `XDG_CONFIG_HOME=` is unset here too.
pub fn path() -> Option<PathBuf> {
    letibot_plugins::paths::config_dir().map(|d| d.join("head.toml"))
}

/// What one line of the file says.
enum Line {
    Pair(String, String),
    Other(String),
}

fn parse(text: &str) -> Vec<Line> {
    text.lines()
        .map(|raw| {
            let l = raw.trim();
            if l.is_empty() || l.starts_with('#') || l.starts_with('[') {
                return Line::Other(raw.to_string());
            }
            match l.split_once('=') {
                Some((k, v)) => Line::Pair(
                    k.trim().to_string(),
                    v.trim().trim_matches('"').trim_matches('\'').to_string(),
                ),
                None => Line::Other(raw.to_string()),
            }
        })
        .collect()
}

/// One file, every head on the box - so a save is a UNION and never a replacement. Each head loads
/// `retired` once at startup, and a save that wrote its own list back whole would discard what
/// another head retired since. `restore` still empties the list: no keys unions to nothing.
pub fn merge_retired(path: &Path, ours: &[String]) -> Vec<String> {
    let (existing, _) = load(path);
    let mut out = existing.retired;
    for k in ours {
        if !out.contains(k) {
            out.push(k.clone());
        }
    }
    let over = out.len().saturating_sub(RETIRED_CAP);
    if over > 0 {
        out.drain(..over);
    }
    out
}

/// The seeded-projects record, unioned with what the file holds - `merge_retired`'s twin, for the
/// same reason. A dropped record is a project that re-seeds, which is the duplicate this feature
/// exists to avoid, so the union is not a courtesy.
pub fn merge_todo_seed(path: &Path, ours: &[String]) -> Vec<String> {
    let (existing, _) = load(path);
    let mut out = existing.todo_seed;
    for k in ours {
        if !out.contains(k) {
            out.push(k.clone());
        }
    }
    out
}

/// Read the file. A missing file is the defaults; a line this build does not
/// understand is reported by name and otherwise ignored, never a refusal to
/// start the head.
pub fn load(path: &Path) -> (HeadPrefs, Vec<String>) {
    let mut p = HeadPrefs::default();
    let mut notes = Vec::new();
    let Ok(text) = std::fs::read_to_string(path) else {
        return (p, notes);
    };
    for line in parse(&text) {
        let Line::Pair(k, v) = line else { continue };
        match k.as_str() {
            "diff" => match DiffPref::parse(&v) {
                Some(d) => p.diff = d,
                None => notes.push(format!("head.toml: diff = {v:?} is not split or unified")),
            },
            "thinking" | "tools" => match v.as_str() {
                "open" | "folded" => {
                    if k == "thinking" {
                        p.thinking = v;
                    } else {
                        p.tools = v;
                    }
                }
                _ => notes.push(format!("head.toml: {k} = {v:?} is not open or folded")),
            },
            "raw_calls" => match v.as_str() {
                "true" | "yes" | "on" => p.raw_calls = true,
                "false" | "no" | "off" => p.raw_calls = false,
                _ => notes.push(format!("head.toml: raw_calls = {v:?} is not true or false")),
            },
            // The todos pane's fold, in the same two words - one spelling for every boolean this
            // file holds, so a person editing it by hand has one rule. The key is the historical
            // one (`HeadPrefs::todos_fold_done` says why).
            "todos_hide_done" => match v.as_str() {
                "true" | "yes" | "on" => p.todos_fold_done = true,
                "false" | "no" | "off" => p.todos_fold_done = false,
                _ => notes.push(format!(
                    "head.toml: todos_hide_done = {v:?} is not true or false"
                )),
            },
            // A set, read by the ONE function this head reads a set with: `Visibility::parse` takes
            // a profile name, a bare switch, or a whole `custom ...` set, where a hand-written list
            // of names refused what this head WRITES. An unknown word is reported and kept in file.
            "verbosity" => match crate::app::Visibility::parse(&v) {
                Ok(_) => p.verbosity = v,
                Err(said) => notes.push(format!("head.toml: {said}")),
            },
            // The starter-todo switch, in its three shapes - see `TodoTemplate`. A value this
            // build cannot read is reported and left in the file, exactly as `verbosity`'s is.
            "todo_template" => match TodoTemplate::parse(&v) {
                Some(t) => p.todo_template = t,
                None => notes.push(
                    "head.toml: todo_template = \"\" is true, false, or a quoted path".to_string(),
                ),
            },
            // The once-per-project record. Same comma-list shape as `retired`, same cap, and the
            // same trade: a key that falls off after `RETIRED_CAP` projects would re-seed that
            // project - 512 projects in, on a box that runs a handful at a time, is a corner.
            "todo_seed" => {
                p.todo_seed = v
                    .split(',')
                    .map(str::trim)
                    .filter(|k| !k.is_empty())
                    .map(str::to_string)
                    .collect();
            }
            // The git field's template: a quoted template, or `false` for the default. `true` is a
            // switch's word in a template's place, and a reader that took it for `the default,
            // please` would be guessing. An empty value is the default too, and is not reported.
            "git_format" => match v.trim() {
                "" | "false" | "no" | "off" => p.git_format = None,
                "true" | "yes" | "on" => notes.push(
                    "head.toml: git_format = true is a QUOTED template, or false for the default"
                        .into(),
                ),
                other => p.git_format = Some(other.to_string()),
            },
            // An empty value is a real value - "nothing is retired" - and not
            // a key this build does not know, so it is not reported as one.
            "retired" => {
                p.retired = v
                    .split(',')
                    .map(str::trim)
                    .filter(|k| !k.is_empty())
                    .map(str::to_string)
                    .collect();
                let over = p.retired.len().saturating_sub(RETIRED_CAP);
                if over > 0 {
                    p.retired.drain(..over);
                }
            }
            // The theme, and single-role overrides on top of it. Their values are read by
            // `rano::theme::resolve` when the head applies them, which is where a bad role or a
            // bad look is reported - so here they are only kept.
            "rooms_sidebar_width" => match v.trim() {
                "" | "false" => p.rooms_sidebar_width = None,
                n => match n.parse::<u16>() {
                    Ok(n) if n > 0 => p.rooms_sidebar_width = Some(n),
                    _ => notes.push(format!(
                        "head.toml: rooms_sidebar_width = {n:?} is a column count or false"
                    )),
                },
            },
            // The editor's column: the width a drag or alt-< / alt-> chose, kept so the next
            // start opens on the same split rather than half the terminal every time.
            "editor_width" => match v.trim() {
                "" | "false" => p.editor_width = None,
                n => match n.parse::<u16>() {
                    Ok(n) if n > 0 => p.editor_width = Some(n),
                    _ => notes.push(format!(
                        "head.toml: editor_width = {n:?} is a column count or false"
                    )),
                },
            },
            "theme" => p.theme = (!v.is_empty()).then_some(v),
            k if k.starts_with("color.") => {
                p.colors.push((k["color.".len()..].to_string(), v));
            }
            other => notes.push(format!("head.toml: `{other}` is not a key this head knows")),
        }
    }
    (p, notes)
}

/// Write the file, keeping every line that is not one of ours - a comment, a
/// key from a newer build - where it was. Creates the directory.
pub fn save(path: &Path, p: &HeadPrefs) -> Result<(), String> {
    let existing = std::fs::read_to_string(path).unwrap_or_default();
    let ours: [(&str, String); 12] = [
        ("diff", format!("\"{}\"", p.diff.as_str())),
        ("thinking", format!("\"{}\"", p.thinking)),
        ("tools", format!("\"{}\"", p.tools)),
        ("raw_calls", p.raw_calls.to_string()),
        ("todos_hide_done", p.todos_fold_done.to_string()),
        ("verbosity", format!("\"{}\"", p.verbosity)),
        // Quoted like the rest, and never multi-line: no key contains a comma or a
        // space, which is what keeps a hand-edited file honest.
        ("retired", format!("\"{}\"", p.retired.join(","))),
        // The switch's own words - a path is quoted, `true`/`false` are bare - and the record,
        // which is hashed keys for the same reason `retired`'s are.
        (
            "todo_template",
            match &p.todo_template {
                TodoTemplate::Path(s) => format!("\"{}\"", s),
                other => other.as_str(),
            },
        ),
        ("todo_seed", format!("\"{}\"", p.todo_seed.join(","))),
        (
            "rooms_sidebar_width",
            p.rooms_sidebar_width
                .map_or_else(|| "false".to_string(), |n| n.to_string()),
        ),
        (
            "editor_width",
            p.editor_width
                .map_or_else(|| "false".to_string(), |n| n.to_string()),
        ),
        // The template itself quoted, or `false` bare - the two words the file may hold.
        (
            "git_format",
            match &p.git_format {
                Some(t) => format!("\"{}\"", t),
                None => "false".into(),
            },
        ),
    ];
    let mut written: std::collections::HashSet<&str> = std::collections::HashSet::new();
    let mut out: Vec<String> = Vec::new();
    for line in parse(&existing) {
        match line {
            Line::Pair(k, _) if ours.iter().any(|(n, _)| *n == k) => {
                let (n, v) = ours.iter().find(|(n, _)| *n == k).unwrap();
                out.push(format!("{n} = {v}"));
                written.insert(n);
            }
            Line::Pair(k, v) => out.push(format!("{k} = \"{v}\"")),
            Line::Other(raw) => out.push(raw),
        }
    }
    if out.is_empty() {
        out.push("# letibot head preferences — edited by the /config pane, or by hand".into());
    }
    for (n, v) in &ours {
        if !written.contains(n) {
            out.push(format!("{n} = {v}"));
        }
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    let mut body = out.join("\n");
    body.push('\n');
    // The reference block is regenerated on every write; what is outside it is kept.
    let body = letibot_config_ref::splice(&body, &letibot_config_ref::files::HEAD)?;
    // Through a temporary file, then one rename: `fs::write` truncates and then writes, so a
    // second process reading at the wrong moment sees a PARTIAL list - and a head that loaded a
    // partial `retired` would save it back. A rename is atomic, so a reader sees one file.
    let tmp = match path.file_name().and_then(|n| n.to_str()) {
        Some(n) => path.with_file_name(format!(".{n}.tmp")),
        None => {
            return Err(format!(
                "{}: has no file name to write beside",
                path.display()
            ));
        }
    };
    std::fs::write(&tmp, body).map_err(|e| format!("{}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, path).map_err(|e| format!("{}: {e}", path.display()))
}

/// Write the `theme` line and nothing else. `/theme` changes one key of a file that also holds the
/// config pane's rows, and a save from here would rewrite those: a setting is not a reason to
/// reformat somebody's file. Every other line, comments included, keeps its own text.
pub fn set_theme(path: &Path, name: &str) -> Result<(), String> {
    let existing = std::fs::read_to_string(path).unwrap_or_default();
    let line = format!("theme = \"{name}\"");
    let mut out: Vec<String> = Vec::new();
    let mut written = false;
    for raw in existing.lines() {
        let trimmed = raw.trim_start();
        let is_theme = !trimmed.starts_with('#')
            && trimmed
                .split_once('=')
                .is_some_and(|(k, _)| k.trim() == "theme");
        if is_theme {
            // Two lines naming the theme are one line's worth of meaning, and the first wins.
            if !written {
                out.push(line.clone());
                written = true;
            }
            continue;
        }
        out.push(raw.to_string());
    }
    if !written {
        // Above the reference block, which `save` regenerates where it stands.
        let at = out
            .iter()
            .position(|l| l.starts_with(letibot_config_ref::BEGIN))
            .unwrap_or(out.len());
        out.insert(at, line);
    }
    let mut body = out.join("\n");
    body.push('\n');
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    // A temporary file and one rename, for `save`'s reason: a reader between the two syscalls of a
    // plain write sees half a file.
    let tmp = match path.file_name().and_then(|n| n.to_str()) {
        Some(n) => path.with_file_name(format!(".{n}.tmp")),
        None => {
            return Err(format!(
                "{}: has no file name to write beside",
                path.display()
            ));
        }
    };
    std::fs::write(&tmp, body).map_err(|e| format!("{}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, path).map_err(|e| format!("{}: {e}", path.display()))
}

#[cfg(test)]
mod tests {

    /// A theme line and colour lines are read, not reported, and a save keeps them - the config
    /// pane rewrites this file, and a hand-edited theme must survive it.
    #[test]
    fn a_theme_and_its_colour_lines_are_read_and_survive_a_save() {
        let path = tmp("theme");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(
            &path,
            "theme = \"gray\"\ncolor.user_block = \"bg:#2f363b\"\ndiff = \"unified\"\n",
        )
        .unwrap();
        let (p, notes) = load(&path);
        assert!(notes.is_empty(), "{notes:?}");
        assert_eq!(p.theme.as_deref(), Some("gray"));
        assert_eq!(p.colors, vec![("user_block".into(), "bg:#2f363b".into())]);
        save(
            &path,
            &HeadPrefs {
                diff: DiffPref::Split,
                ..p
            },
        )
        .unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("theme = \"gray\""), "{text}");
        assert!(text.contains("color.user_block = \"bg:#2f363b\""), "{text}");
        assert!(text.contains("diff = \"split\""), "{text}");
    }

    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("letibot-prefs-{}-{}", name, std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d.join("head.toml")
    }

    /// A save leaves no half-written file behind, and no debris beside it: the write goes through a
    /// temporary file and one rename, so a reader sees the old file or the new one. This asserts
    /// the rename happened and the temporary is gone.
    #[test]
    fn a_save_replaces_the_file_whole_and_leaves_nothing_beside_it() {
        let p = tmp("atomic");
        let many: Vec<String> = (0..40)
            .map(|i| format!("w|code{i}|17900000000{i:02}|deadbeef{i:08}"))
            .collect();
        save(
            &p,
            &HeadPrefs {
                retired: many.clone(),
                ..Default::default()
            },
        )
        .unwrap();
        let (back, notes) = load(&p);
        assert!(notes.is_empty(), "{notes:?}");
        assert_eq!(
            back.retired, many,
            "the list did not survive the round trip"
        );

        let dir = p.parent().unwrap();
        let debris: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().to_string())
            .filter(|n| n != "head.toml")
            .collect();
        assert!(debris.is_empty(), "the save left these behind: {debris:?}");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A key another head recorded survives this head's save: the file is one file for every head
    /// on the box, and each loads it once, so a save that wrote its own list back whole would
    /// discard what the other retired since.
    #[test]
    fn a_merge_keeps_both_heads_keys_and_stays_capped() {
        let p = tmp("merge");
        save(
            &p,
            &HeadPrefs {
                retired: vec!["w|theirs|1|aaaa".into()],
                ..Default::default()
            },
        )
        .unwrap();
        let merged = merge_retired(
            &p,
            &["w|mine|2|bbbb".to_string(), "w|theirs|1|aaaa".to_string()],
        );
        assert!(
            merged.contains(&"w|theirs|1|aaaa".to_string()),
            "{merged:?}"
        );
        assert!(merged.contains(&"w|mine|2|bbbb".to_string()), "{merged:?}");
        assert_eq!(merged.len(), 2, "a duplicate was kept: {merged:?}");

        // And the cap holds, with the oldest out.
        let flood: Vec<String> = (0..(RETIRED_CAP + 5))
            .map(|i| format!("w|f{i}|0|0"))
            .collect();
        assert_eq!(merge_retired(&p, &flood).len(), RETIRED_CAP);
        let _ = std::fs::remove_dir_all(p.parent().unwrap());
    }

    #[test]
    fn a_missing_file_is_the_defaults_and_a_save_round_trips() {
        let p = tmp("rt");
        let (prefs, notes) = load(&p);
        assert_eq!(prefs, HeadPrefs::default());
        assert!(notes.is_empty());
        let changed = HeadPrefs {
            diff: DiffPref::Unified,
            thinking: "open".into(),
            tools: "folded".into(),
            raw_calls: true,
            // The rung, which is the setting that has to outlive a restart.
            verbosity: "conversation".into(),
            // The round trip, in one key: the comma is the separator
            // and the key contains none, which is what makes this one line.
            retired: vec!["w|gate-timeout|1789000000000|5f2c9a0b1d3e4f67".into()],
            ..Default::default()
        };
        save(&p, &changed).unwrap();
        let (back, notes) = load(&p);
        assert_eq!(back, changed);
        assert!(notes.is_empty(), "{notes:?}");
        let _ = std::fs::remove_dir_all(p.parent().unwrap());
    }

    /// A person's comment and a key from a newer build survive a save; a value
    /// this build cannot read is named, not swallowed.
    #[test]
    fn unknown_lines_are_kept_and_bad_values_are_named() {
        let p = tmp("keep");
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(
            &p,
            "# mine\ndiff = \"unified\"\nfuture_key = \"x\"\nthinking = \"sideways\"\n",
        )
        .unwrap();
        let (prefs, notes) = load(&p);
        assert_eq!(prefs.diff, DiffPref::Unified);
        assert_eq!(
            prefs.thinking, "folded",
            "a bad value fell back to the default"
        );
        assert!(notes.iter().any(|n| n.contains("future_key")), "{notes:?}");
        assert!(notes.iter().any(|n| n.contains("sideways")), "{notes:?}");
        save(
            &p,
            &HeadPrefs {
                diff: DiffPref::Split,
                ..prefs
            },
        )
        .unwrap();
        let text = std::fs::read_to_string(&p).unwrap();
        assert!(
            letibot_config_ref::strip(&text).starts_with("# mine\n"),
            "{text}"
        );
        assert!(text.contains("diff = \"split\""), "{text}");
        assert!(text.contains("future_key = \"x\""), "{text}");
        assert_eq!(text.matches("diff =").count(), 1, "{text}");
        let _ = std::fs::remove_dir_all(p.parent().unwrap());
    }

    /// `todo_template`'s three shapes round-trip, and a shape this build cannot read is reported
    /// rather than guessed at: an empty value is neither off nor a path.
    #[test]
    fn todo_template_round_trips_its_three_shapes() {
        let dir = std::env::temp_dir().join(format!("letibot-tpl-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("head.toml");
        for (value, parsed) in [
            ("false", TodoTemplate::Off),
            ("true", TodoTemplate::Default),
            (
                "\"~/checklists/x.md\"",
                TodoTemplate::Path("~/checklists/x.md".into()),
            ),
        ] {
            std::fs::write(&p, format!("todo_template = {value}\n")).unwrap();
            let (prefs, notes) = load(&p);
            assert_eq!(prefs.todo_template, parsed, "reading {value}: {notes:?}");
            save(&p, &prefs).unwrap();
            let (again, notes) = load(&p);
            assert_eq!(again.todo_template, parsed, "round trip {value}: {notes:?}");
        }
        // The words this build refuses.
        std::fs::write(&p, "todo_template = \"\"\n").unwrap();
        let (prefs, notes) = load(&p);
        assert_eq!(prefs.todo_template, TodoTemplate::Off, "off, not a guess");
        assert!(
            notes.iter().any(|n| n.contains("todo_template")),
            "said: {notes:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The seeded-projects record unions on write - `merge_retired`'s twin, and for its reason: two
    /// heads share this file, and a dropped record is a project that re-seeds.
    #[test]
    fn todo_seed_unions_across_heads() {
        let dir = std::env::temp_dir().join(format!("letibot-seedrec-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("head.toml");
        std::fs::write(&p, "todo_seed = \"aaaaaaaaaaaaaaaa,bbbbbbbbbbbbbbbb\"\n").unwrap();
        let ours = vec![
            "cccccccccccccccc".to_string(),
            "aaaaaaaaaaaaaaaa".to_string(),
        ];
        let merged = merge_todo_seed(&p, &ours);
        assert_eq!(
            merged,
            vec![
                "aaaaaaaaaaaaaaaa".to_string(),
                "bbbbbbbbbbbbbbbb".to_string(),
                "cccccccccccccccc".to_string(),
            ],
            "the file's keys survived a head that never saw them"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn load_text(name: &str, text: &str) -> Vec<String> {
        let p = tmp(name);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, text).unwrap();
        let (_, notes) = load(&p);
        let _ = std::fs::remove_dir_all(p.parent().unwrap());
        notes
    }

    /// Every key the reference lists loads its example without a note.
    #[test]
    fn every_listed_key_is_read() {
        let f = &letibot_config_ref::files::HEAD;
        for (_, key) in f.keys() {
            let line = format!(
                "{} = {}\n",
                letibot_config_ref::probe::concrete(key.key),
                key.example
            );
            let notes = load_text("ref-listed", &line);
            assert!(notes.is_empty(), "{line}: {notes:?}");
        }
    }

    /// No literal in this parser's source is a key it reads and the reference does not list.
    #[test]
    fn every_read_key_is_listed() {
        let f = &letibot_config_ref::files::HEAD;
        let mut unlisted = Vec::new();
        for c in letibot_config_ref::probe::literals(include_str!("prefs.rs")) {
            if f.keys()
                .any(|(_, k)| letibot_config_ref::probe::matches(k.key, &c))
            {
                continue;
            }
            let notes = load_text("ref-unlisted", &format!("{c} = \"x\"\n"));
            if !notes
                .iter()
                .any(|n| n.contains("is not a key this head knows"))
            {
                unlisted.push(c);
            }
        }
        assert!(
            unlisted.is_empty(),
            "read but not in the reference: {unlisted:?}"
        );
    }

    /// A save writes the reference block on top and regenerates it in place, keeping the
    /// operator's comments and unknown lines.
    #[test]
    fn a_save_regenerates_the_reference_block() {
        let p = tmp("ref-block");
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, "# mine\nfuture_key = \"v\"\n").unwrap();
        save(&p, &HeadPrefs::default()).unwrap();
        let first = std::fs::read_to_string(&p).unwrap();
        assert!(first.starts_with(letibot_config_ref::BEGIN), "{first}");
        assert!(first.contains("#   diff: "), "{first}");
        assert!(first.contains("# mine\nfuture_key = \"v\"\n"), "{first}");
        save(&p, &HeadPrefs::default()).unwrap();
        let second = std::fs::read_to_string(&p).unwrap();
        assert_eq!(first, second);
        assert_eq!(second.matches(letibot_config_ref::BEGIN).count(), 1);
        let _ = std::fs::remove_dir_all(p.parent().unwrap());
    }

    /// The theme reference lists exactly rano's roles.
    #[test]
    fn every_theme_role_is_listed() {
        let roles: std::collections::BTreeSet<String> =
            rano::style::Role::ALL.iter().map(|r| r.name()).collect();
        let listed: std::collections::BTreeSet<String> = letibot_config_ref::files::THEME
            .keys()
            .map(|(_, k)| k.key.to_string())
            .collect();
        assert_eq!(roles, listed);
    }
}
