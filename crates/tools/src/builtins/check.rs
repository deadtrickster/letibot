//! `check`: the operator's check script on another box, run by the daemon for a session whose
//! boundary refuses it the key (`docs/check-door.md`).

use std::path::PathBuf;

use serde_json::Value;

use crate::backend::ExecBackend;
use crate::runtime::{Invocation, InvokeCtx, Tool};
use crate::schema::{Access, ToolSchema};

/// The name this tool is registered and seated by.
pub const TOOL: &str = "check";

#[derive(Default)]
pub struct Check {
    /// A test's settings file, instead of the operator's `leticode.toml`.
    file: Option<PathBuf>,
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
    pub fn answer(&self, _args: &Value, _backend: &dyn ExecBackend) -> Invocation {
        Invocation::not_run("the check door is not built", "Nothing was run.")
    }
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
