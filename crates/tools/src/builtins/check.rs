//! `check`: the operator's check script on another box, run by the daemon for a session whose
//! boundary refuses it the key (`docs/check-door.md`).

mod carry;
mod job;
mod settings;
mod verdict;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::Value;

use self::job::{CheckJob, Place, short};
use self::settings::Settings;
use crate::backend::ExecBackend;
use crate::exec::Aggregate;
use crate::runtime::{Invocation, InvokeCtx, Tool};
use crate::schema::{Access, ToolSchema};

/// The name this tool is registered and seated by.
pub const TOOL: &str = "check";

#[derive(Default)]
pub struct Check {
    /// A test's settings file, instead of the operator's `leticode.toml`.
    file: Option<PathBuf>,
    /// This session's last check. Held through a start, so two calls cannot both find it free.
    last: Mutex<Option<Arc<CheckJob>>>,
}

impl Check {
    pub fn new() -> Check {
        Check::default()
    }

    /// Read this settings file instead of the operator's.
    pub fn with_file(mut self, file: impl Into<PathBuf>) -> Check {
        self.file = Some(file.into());
        self
    }

    /// The whole tool, without a call context.
    pub fn answer(&self, args: &Value, backend: &dyn ExecBackend) -> Invocation {
        match self.start(args, backend) {
            Ok(started) => started,
            Err(refused) => *refused,
        }
    }

    fn start(
        &self,
        args: &Value,
        backend: &dyn ExecBackend,
    ) -> Result<Invocation, Box<Invocation>> {
        let failed =
            |reason: &str, body: String| Box::new(Invocation::failed(reason.to_string(), body));
        let crates = crates_of(args).map_err(|why| {
            failed(
                "`crates` is not a list of package names",
                format!("{why} Give `crates: [\"letibot-tools\"]`. Nothing was run."),
            )
        })?;
        let file = self.file.clone().or_else(crate::lifecycle::config_file);
        let settings = match file.as_deref().map(Settings::load) {
            Some(Ok(Some(settings))) => settings,
            Some(Err(why)) => {
                return Err(failed("`[check]` could not be read", why));
            }
            Some(Ok(None)) | None => {
                return Err(Box::new(Invocation::not_run(
                    "no check box is configured",
                    "The operator's `leticode.toml` has no `[check]` table, which names the script \
                     and the boxes (`docs/check-door.md`). Nothing was run.",
                )));
            }
        };
        if let Some(place) = writable_at(&settings.script, backend) {
            return Err(failed(
                "the check script is this session's to write",
                format!(
                    "{} is inside {}, which this session can write. The daemon runs that script \
                     outside every boundary, so it has to live where no session writes. Nothing was \
                     run.",
                    settings.script.display(),
                    place.display()
                ),
            ));
        }
        let Some(host) = backend.processes_arc() else {
            return Err(failed(
                "this session has no job table",
                "A check is a job of the session, and this one cannot hold jobs. Nothing was run."
                    .into(),
            ));
        };
        let mut last = self.last.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(job) = last.as_ref().filter(|j| j.state().is_running()) {
            return Err(failed(
                "this session already has a check running",
                format!(
                    "`{}` is still running ({}). Its verdict reaches you on its own; `job_kill` ends \
                     it. Nothing was run.",
                    job.handle,
                    job.command()
                ),
            ));
        }
        let asked = match args.get("box") {
            None | Some(Value::Null) => None,
            Some(v) => Some(v.as_str().unwrap_or_default()),
        };
        let Some(place) = Place::take(asked, &settings.boxes) else {
            let names: Vec<&str> = settings.boxes.keys().map(String::as_str).collect();
            return Err(failed(
                "no such check box",
                format!(
                    "The configured boxes are: {}. Nothing was run.",
                    names.join(", ")
                ),
            ));
        };
        let carried = carry::carry(backend).map_err(|why| {
            failed(
                "this session's HEAD could not be carried to a check",
                format!("{why}. Nothing was run."),
            )
        })?;
        let on = place.name().to_string();
        let what = format!("{} on {on}: {}", short(&carried.head), crates.join(" "));
        let dirty = carried.dirty;
        let slug = host.claim_name(TOOL);
        let job = CheckJob::start(&settings, crates, carried, place, slug.clone())
            .map_err(|why| failed("the check script did not start", why))?;
        if let Err(why) = host.hold(&job.handle, Arc::clone(&job) as Arc<dyn Aggregate>) {
            job.kill("its session, which cannot hold it");
            return Err(failed(
                "this session's job table cannot hold a check",
                why.to_string(),
            ));
        }
        *last = Some(Arc::clone(&job));
        let handle = &job.handle.0;
        let mut started = Invocation::backgrounded(
            handle.clone(),
            Duration::ZERO,
            letibot_transcript::Backgrounding::Asked,
            format!(
                "`job_output` with job=\"{handle}\" reads the script's output so far; `job_kill` ends it."
            ),
            format!(
                "started `{}`: {what}\n\n{}\n",
                crate::exec::job_label(Some(&slug), handle),
                super::DELIVERED,
            ),
        );
        if dirty {
            started.payload.push_str(
                "\nThe tree has uncommitted changes, and they are not in this check. Commit first if \
                 they matter.\n",
            );
        }
        Ok(started)
    }
}

fn crates_of(args: &Value) -> Result<Vec<String>, String> {
    let listed = args
        .get("crates")
        .and_then(Value::as_array)
        .filter(|l| !l.is_empty())
        .ok_or("`crates` is missing or empty.")?;
    let mut out: Vec<String> = Vec::new();
    for item in listed {
        // The list crosses a remote shell as one word per package.
        match item.as_str() {
            Some(name) if settings::plain(name, "-_") => {
                if !out.iter().any(|o| o == name) {
                    out.push(name.to_string());
                }
            }
            _ => {
                return Err(format!(
                    "`crates` holds {item}, which is not a package name."
                ));
            }
        }
    }
    Ok(out)
}

/// The place this session can write that holds `script`, if one does. Resolved first: a link to a
/// writable file is a writable script.
fn writable_at(script: &Path, backend: &dyn ExecBackend) -> Option<PathBuf> {
    let real = |p: &Path| p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
    let script = real(script);
    backend
        .writable_places()
        .into_iter()
        .find(|place| script.starts_with(real(place)))
}

impl Tool for Check {
    fn schema(&self) -> ToolSchema {
        ToolSchema::new(
            TOOL,
            "Check this session's committed HEAD on one of the operator's check boxes: fmt, clippy and \
             the named crates' tests. The daemon sends the commits and holds the key, so no ssh is \
             needed here. Uncommitted changes are not sent. Returns a job handle at once; the \
             settlement carries counts per crate, NEW failing test names and the first panic lines. \
             One check per session at a time.",
            serde_json::json!({
                "type": "object",
                "properties": {
                    "crates": {"type": "array", "items": {"type": "string"}, "description": "The packages whose tests run, by cargo package name."},
                    "box": {"type": "string", "description": "A box from `[check.box.<name>]`; left out, the one with the fewest checks running."}
                },
                "required": ["crates"]
            }),
            // The commits leave this box and run where the network is open, so it is judged as egress.
            Access::Network,
        )
    }

    fn invoke(&self, ctx: &mut InvokeCtx<'_>, args: &Value) -> Invocation {
        self.answer(args, ctx.backend)
    }
}
