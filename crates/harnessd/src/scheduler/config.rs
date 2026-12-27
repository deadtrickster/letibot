//! Schedule rows from `projects.toml`: `[project.NAME.schedule.SNAME]`, beside the project's
//! folders. head-api ignores keys it does not know, so these rows cost the projects reader nothing;
//! and this reader ignores the keys under a project that are head-api's (`repo`, `prefer`,
//! `members`, `engine`), so a daemon older than one of them still parses the file it is written into.

use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use super::cron::Trigger;

/// How long a run may take when its row names no `deadline`.
pub const DEFAULT_DEADLINE: Duration = Duration::from_secs(3600);

#[derive(Debug, Default, Deserialize)]
struct RawFile {
    #[serde(default)]
    project: BTreeMap<String, RawProject>,
    #[serde(default)]
    scheduler: RawScheduler,
}

#[derive(Debug, Default, Deserialize)]
struct RawScheduler {
    hub: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct RawProject {
    #[serde(default)]
    folders: BTreeMap<String, String>,
    model: Option<String>,
    mode: Option<String>,
    #[serde(default)]
    schedule: BTreeMap<String, toml::Value>,
}

/// Unknown keys refuse the row: a misspelt guard that is silently ignored would run when the
/// operator said it must not.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawSchedule {
    when: String,
    run: RawRun,
    verify: Option<Vec<String>>,
    missed: Option<String>,
    overlap: Option<String>,
    deadline: Option<String>,
    owner: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum Boxes {
    One(String),
    Many(Vec<String>),
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawRun {
    command: Option<Vec<String>>,
    prompt: Option<String>,
    flow: Option<String>,
    #[serde(rename = "box")]
    box_: Option<Boxes>,
    session: Option<String>,
    model: Option<String>,
    mode: Option<String>,
    package: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Action {
    /// An argv, run in the project's folder on each box in turn (the hub when none is named).
    Command {
        argv: Vec<String>,
        boxes: Vec<String>,
    },
    /// A prompt into a new session in the project's hub folder, or into the named session.
    Prompt {
        text: String,
        #[serde(default)]
        host: Option<String>,
        #[serde(default)]
        session: Option<String>,
        #[serde(default)]
        model: Option<String>,
        #[serde(default)]
        mode: Option<String>,
        #[serde(default)]
        package: Option<String>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Missed {
    Once,
    Skip,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Schedule {
    /// `project/name`: what the CLI, the state file and the board call it.
    pub id: String,
    pub project: String,
    pub when: String,
    pub trigger: Trigger,
    pub action: Action,
    pub verify: Option<Vec<String>>,
    pub missed: Missed,
    pub deadline: Duration,
    pub owner: String,
    /// The project's folders by box, as written (`~` unexpanded: it is that box's home).
    pub folders: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Default)]
pub struct Loaded {
    pub schedules: Vec<Schedule>,
    /// One sentence per refused row or file, said by `letibot schedule ls`.
    pub errors: Vec<String>,
    /// `[scheduler] hub`: the one box whose coordinator fires. Unset fires wherever the file is.
    pub hub: Option<String>,
}

pub fn load(path: &Path) -> Loaded {
    match std::fs::read_to_string(path) {
        Ok(text) => parse(&text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Loaded::default(),
        Err(e) => Loaded {
            errors: vec![format!("{}: {e}", path.display())],
            ..Loaded::default()
        },
    }
}

pub fn parse(text: &str) -> Loaded {
    let raw: RawFile = match toml::from_str(text) {
        Ok(r) => r,
        Err(e) => {
            return Loaded {
                errors: vec![format!("projects.toml does not parse: {e}")],
                ..Loaded::default()
            };
        }
    };
    let mut out = Loaded {
        hub: raw.scheduler.hub,
        ..Loaded::default()
    };
    for (project, mut p) in raw.project {
        for (name, value) in std::mem::take(&mut p.schedule) {
            let id = format!("{project}/{name}");
            match row(&id, &project, value, &p) {
                Ok(s) => out.schedules.push(s),
                Err(why) => out.errors.push(format!("schedule `{id}`: {why}")),
            }
        }
    }
    out
}

fn row(id: &str, project: &str, value: toml::Value, p: &RawProject) -> Result<Schedule, String> {
    let raw: RawSchedule = value.try_into().map_err(|e| e.to_string())?;
    let trigger = Trigger::parse(&raw.when)?;
    let boxes = match raw.run.box_ {
        None => Vec::new(),
        Some(Boxes::One(b)) => vec![b],
        Some(Boxes::Many(v)) => v,
    };
    let action = match (raw.run.command, raw.run.prompt, raw.run.flow) {
        (_, _, Some(_)) => return Err("`flow` runs are not built yet".into()),
        (Some(argv), None, None) => {
            if argv.is_empty() || argv[0].trim().is_empty() {
                return Err("`command` is empty".into());
            }
            if raw.run.session.is_some() || raw.run.package.is_some() {
                return Err("`session` and `package` belong to a `prompt`".into());
            }
            Action::Command { argv, boxes }
        }
        (None, Some(text), None) => {
            if text.trim().is_empty() {
                return Err("`prompt` is empty".into());
            }
            if boxes.len() > 1 {
                return Err("a `prompt` runs on one `box`".into());
            }
            if raw.run.session.is_some() && raw.run.package.is_some() {
                return Err("a named `session` already has its worktree; drop `package`".into());
            }
            Action::Prompt {
                text,
                host: boxes.into_iter().next(),
                session: raw.run.session,
                model: raw.run.model.or_else(|| p.model.clone()),
                mode: raw.run.mode.or_else(|| p.mode.clone()),
                package: raw.run.package,
            }
        }
        _ => return Err("`run` names exactly one of `command` or `prompt`".into()),
    };
    let missed = match raw.missed.as_deref() {
        None | Some("once") => Missed::Once,
        Some("skip") => Missed::Skip,
        Some(o) => return Err(format!("`missed = \"{o}\"`: once or skip")),
    };
    match raw.overlap.as_deref() {
        None | Some("skip") => {}
        Some(o) => return Err(format!("`overlap = \"{o}\"`: only skip is built")),
    }
    let deadline = match raw.deadline.as_deref() {
        None => DEFAULT_DEADLINE,
        Some(d) => letibot_paths::parse_span(d)?,
    };
    if deadline.is_zero() {
        return Err("`deadline` is zero".into());
    }
    if let Some(v) = &raw.verify
        && v.is_empty()
    {
        return Err("`verify` is empty".into());
    }
    Ok(Schedule {
        id: id.to_string(),
        project: project.to_string(),
        when: raw.when,
        trigger,
        action,
        verify: raw.verify,
        missed,
        deadline,
        owner: raw
            .owner
            .filter(|o| !o.trim().is_empty())
            .unwrap_or_else(|| "operator".into()),
        folders: p.folders.clone(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const FILE: &str = r#"
[scheduler]
hub = "lab2x1"

[project.letibot]
folders = { lab2x1 = "~/Projects/letibot/letibot", lab1x2 = "~/Projects/letibot" }
mode = "automode"
lake = true

[project.letibot.schedule.gc-targets]
when = "cron 30 4 * * *"
run = { command = ["letibot", "gc", "--targets"], box = ["lab1x1", "lab1x2"] }
deadline = "30m"
owner = "cc@letibot"

[project.letibot.schedule.deslop]
when = "cron 0 2 * * *"
run = { prompt = "deslop", package = "deslop" }
verify = ["same-code", "{worktree}", "{base}"]
deadline = "4h"

[project.letibot.schedule.typo]
when = "cron 0 2 * * *"
run = { command = ["true"] }
quiet = "00:00-07:00"
"#;

    #[test]
    fn rows_parse_and_a_bad_row_is_said_alone() {
        let l = parse(FILE);
        assert_eq!(l.hub.as_deref(), Some("lab2x1"));
        assert_eq!(l.schedules.len(), 2, "{:?}", l.errors);
        assert_eq!(l.errors.len(), 1);
        assert!(l.errors[0].contains("letibot/typo"), "{}", l.errors[0]);
        let gc = l.schedules.iter().find(|s| s.id == "letibot/gc-targets");
        let gc = gc.unwrap();
        assert_eq!(gc.deadline, Duration::from_secs(1800));
        assert_eq!(
            gc.action,
            Action::Command {
                argv: vec!["letibot".into(), "gc".into(), "--targets".into()],
                boxes: vec!["lab1x1".into(), "lab1x2".into()],
            }
        );
        let d = l
            .schedules
            .iter()
            .find(|s| s.id == "letibot/deslop")
            .unwrap();
        assert_eq!(d.owner, "operator");
        match &d.action {
            Action::Prompt { mode, package, .. } => {
                assert_eq!(mode.as_deref(), Some("automode"));
                assert_eq!(package.as_deref(), Some("deslop"));
            }
            other => panic!("{other:?}"),
        }
    }

    /// `repo` under a project is head-api's key - the checkout inside the folder a package is cut
    /// from. This reader leaves it alone: a daemon older than the key still parses the file.
    #[test]
    fn a_repo_key_under_a_project_is_left_alone_and_its_schedules_still_parse() {
        let l = parse(
            "[project.knative]\nfolders = { lab2x1 = \"~/Projects/knative\" }\n\
             repo = \"eventing-rabbitmq\"\n\n[project.knative.schedule.nightly]\n\
             when = \"cron 0 2 * * *\"\nrun = { prompt = \"go test ./...\", package = \"knative-{date}\" }\n",
        );
        assert!(l.errors.is_empty(), "{:?}", l.errors);
        assert_eq!(l.schedules.len(), 1);
        assert_eq!(l.schedules[0].id, "knative/nightly");
        assert_eq!(l.schedules[0].folders["lab2x1"], "~/Projects/knative");
    }

    /// The two examples in `docs/scheduler.md` are rows this reader takes.
    #[test]
    fn the_documented_examples_parse() {
        let doc = std::fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/scheduler.md"),
        )
        .unwrap();
        let start = doc.find("## Examples").unwrap();
        let mut toml = String::from("[project.letibot]\nfolders = { lab2x1 = \"~/x\" }\n");
        for block in doc[start..].split("```toml").skip(1) {
            toml.push_str(block.split("```").next().unwrap());
        }
        let l = parse(&toml);
        assert!(l.errors.is_empty(), "{:?}", l.errors);
        let ids: Vec<&str> = l.schedules.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, ["letibot/deslop", "letibot/gc-targets"]);
        assert_eq!(l.schedules[0].verify.as_ref().unwrap()[0], "same-code");
    }

    #[test]
    fn flows_events_and_queue_one_wait_for_their_slices() {
        for (row, word) in [
            (
                "when = \"on landed main\"\nrun = { command = [\"x\"] }",
                "event",
            ),
            ("when = \"every 1h\"\nrun = { flow = \"deslop\" }", "flow"),
            (
                "when = \"every 1h\"\nrun = { command = [\"x\"] }\noverlap = \"queue-one\"",
                "skip",
            ),
        ] {
            let l = parse(&format!(
                "[project.p]\nfolders = {{ a = \"/x\" }}\n[project.p.schedule.s]\n{row}\n"
            ));
            assert!(l.schedules.is_empty());
            assert!(l.errors[0].contains(word), "{}", l.errors[0]);
        }
    }
}
