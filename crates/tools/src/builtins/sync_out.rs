//! `sync_out`: the door that carries a VM session's commits into the host worktree WHILE the VM
//! is still up.
//!
//! A guest works on a copy, and firecode delivers that copy when the VM stops. That is the right
//! shape for the work and the wrong shape for a check: the landing check reads the HOST worktree,
//! so a package could not judge its own commits until it was over. The door is the missing step —
//! the same carriage the stop's rescue already uses (a bundle staged in the guest, read out over
//! `firecode in`, git on this box fetches it), so no HTTP server is started inside a guest and no
//! new path into this box exists. One rule makes it safe to expose to a session: the host branch
//! moves by fast-forward only. A host that moved is refused with its own two tips, and nothing on
//! it is merged, rebased or overwritten.

use serde_json::Value;

use crate::firecode::keep;
use crate::runtime::{Invocation, InvokeCtx, Tool};
use crate::schema::{Access, ToolSchema};

/// The tool's name, spelled once: the registry, the seat table and any sentence that points at
/// the door all take it from here.
pub const SYNC_OUT_TOOL: &str = "sync_out";

pub struct SyncOut;

impl Tool for SyncOut {
    fn schema(&self) -> ToolSchema {
        ToolSchema::new(
            SYNC_OUT_TOOL,
            "Carry this session's committed branch out of the firecode VM its tools run in and \
             into the host worktree the copy was made from, so a check that reads that worktree \
             can judge your commits while the VM is still up. Takes no arguments, carries one \
             branch (the one the copy was cut on) and moves the host branch by fast-forward only: \
             a host branch that moved is refused with the reason and left as it was. Answers the \
             branch, the commits taken and the new host tip. Uncommitted work is not carried - it \
             stays in the guest until the VM stops.",
            serde_json::json!({
                "type": "object",
                "properties": {}
            }),
            Access::Write,
        )
    }

    fn invoke(&self, ctx: &mut InvokeCtx<'_>, _args: &Value) -> Invocation {
        let Some(outcome) = ctx.backend.sync_out() else {
            return Invocation::not_run(
                "this session's work is already where its own tools can read it",
                format!(
                    "`sync_out` carries a firecode VM's commits back into the host worktree the \
                     copy was made from. This session's tools run {} - `bash` there already sees \
                     the work. Nothing was carried.",
                    ctx.backend.describe()
                ),
            );
        };
        match outcome {
            Ok(s) => Invocation::ok(answer(&s)),
            Err(reason) => Invocation::failed(
                reason,
                "Nothing on the host was changed. The guest's branch is whole where it is: commit \
                 what you have and call again, or report the work as it stands and let firecode's \
                 copy-out deliver it when the VM stops.",
            ),
        }
    }
}

/// The answer the package reads: what moved, where it landed, and - said every time it is true -
/// that the uncommitted half of its tree did not come.
fn answer(s: &keep::Synced) -> String {
    let worktree = s.worktree.display();
    let head = if s.commits == 0 {
        format!(
            "Nothing to carry: `{}` in {worktree} already holds the guest's tip ({}).",
            s.branch,
            keep::short(&s.to)
        )
    } else {
        format!(
            "Carried `{}`: {} -> {} ({} commit{}) into {worktree}. A check run against that \
             worktree now reads this commit.",
            s.branch,
            keep::short(&s.from),
            keep::short(&s.to),
            s.commits,
            if s.commits == 1 { "" } else { "s" }
        )
    };
    if !s.dirty {
        return head;
    }
    format!(
        "{head}\n\nThe guest's tree has changes that are NOT committed, and those were not \
         carried - commit them and call again, or they come out only with the copy-out when the \
         VM stops."
    )
}

#[cfg(test)]
mod tests;
