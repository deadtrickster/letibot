//! The example workflow: what a checkout is at. One step, then two side by side that both come
//! after it. The one argument is the checkout; without it, the folder the run was started in.

use letibot_workflow::export_workflow;
use letibot_workflow::guest::{Command, Ctx, Error};

#[derive(Debug, serde::Serialize)]
pub struct Facts {
    pub head: String,
    pub commits: u64,
    pub clean: bool,
}

pub async fn repo_facts(ctx: Ctx, args: Vec<String>) -> Result<Facts, Error> {
    let dir = args.first().cloned().unwrap_or_else(|| ".".into());
    // Every command here only reads, so the host may run one again after a crash.
    let git = |words: &[&str]| {
        Command::new(std::iter::once("git").chain(words.iter().copied()))
            .dir(dir.clone())
            .deadline_s(60)
            .idempotent()
    };

    let head = ctx.run("head", git(&["rev-parse", "HEAD"])).await?.text()?;

    // Asked for before either is awaited, so they run together.
    let commits = ctx.run("commits", git(&["rev-list", "--count", &head]));
    let changes = ctx.run("changes", git(&["status", "--porcelain"]));

    Ok(Facts {
        commits: commits.await?.json()?,
        clean: changes.await?.text()?.is_empty(),
        head,
    })
}

export_workflow!(repo_facts);
