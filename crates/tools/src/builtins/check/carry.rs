//! The session's HEAD, carried out of its boundary as a bundle and unpacked into a repository of the
//! daemon's own. The daemon never runs git in the session's tree, whose hooks and config are the
//! session's to write.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::backend::{Command, ExecBackend};
use crate::firecode::keep::MAX_BUNDLE;

/// Run in the session, by its own backend: `CHECK <head> <main ref> <dirty> <bytes>`, or one reason.
/// `pkg/` is the brief the host wrote into the tree, not the session's work.
const STAGE: &str = "head=$(git rev-parse -q --verify 'HEAD^{commit}') || { echo 'CHECK no-head'; exit 0; }
main=
for r in refs/remotes/origin/main refs/heads/main; do
  if git rev-parse -q --verify \"$r^{commit}\" >/dev/null; then main=$r; break; fi
done
[ -n \"$main\" ] || { echo 'CHECK no-main'; exit 0; }
dirty=0
[ -z \"$(git status --porcelain -- ':/' ':(exclude,top)pkg' 2>/dev/null | head -c1)\" ] || dirty=1
git bundle create \"$1\" HEAD \"$main\" >/dev/null 2>&1 || { rm -f \"$1\"; echo 'CHECK no-bundle'; exit 0; }
echo \"CHECK $head $main $dirty $(wc -c <\"$1\" | tr -d ' ')\"";

static N: AtomicU64 = AtomicU64::new(0);

/// The repository the script is handed. Removed when dropped.
pub struct Carried {
    dir: PathBuf,
    pub head: String,
    pub dirty: bool,
}

impl Carried {
    pub fn repo(&self) -> PathBuf {
        self.dir.join("repo.git")
    }
}

impl Drop for Carried {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

pub fn carry(backend: &dyn ExecBackend) -> Result<Carried, String> {
    let tag = format!(
        "{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    );
    let bundle = format!(".letibot-check-{tag}.bundle");
    let staged = stage(backend, &bundle);
    let bytes = staged.as_ref().ok().map(|_| backend.read(&bundle));
    // Removed whatever happened to the read: it sits in the session's tree.
    let _ = run(backend, &["rm", "-f", &bundle]);
    let staged = staged?;
    let bytes = bytes
        .expect("read only when it was staged")
        .map_err(|e| format!("the bundle could not be read out of the session: {e}"))?;

    let dir = std::env::temp_dir().join(format!("letibot-check-{tag}"));
    {
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&dir)
            .map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    let carried = Carried {
        dir,
        head: staged.head,
        dirty: staged.dirty,
    };
    let file = carried.dir.join("head.bundle");
    std::fs::write(&file, &bytes).map_err(|e| format!("{}: {e}", file.display()))?;
    let repo = carried.repo();
    git(&carried.dir, &["init", "-q", "--bare", "repo.git"])?;
    git(
        &repo,
        &[
            "fetch",
            "-q",
            "--no-tags",
            &file.to_string_lossy(),
            "+HEAD:refs/heads/check",
            &format!("+{}:refs/remotes/origin/main", staged.main),
        ],
    )?;
    git(&repo, &["symbolic-ref", "HEAD", "refs/heads/check"])?;
    let got = git(&repo, &["rev-parse", "HEAD"])?;
    if got != carried.head {
        return Err(format!(
            "the bundle holds {got} and the session's HEAD is {}",
            carried.head
        ));
    }
    let _ = std::fs::remove_file(&file);
    Ok(carried)
}

struct Staged {
    head: String,
    main: &'static str,
    dirty: bool,
}

fn stage(backend: &dyn ExecBackend, bundle: &str) -> Result<Staged, String> {
    let out = run(backend, &["sh", "-c", STAGE, "sh", bundle])?;
    let line = out
        .lines()
        .find_map(|l| l.trim().strip_prefix("CHECK "))
        .ok_or_else(|| format!("git in the session's tree said: {}", out.trim()))?;
    let words: Vec<&str> = line.split_whitespace().collect();
    match words.as_slice() {
        ["no-head"] => Err("the session's folder is not a git repository with a commit".into()),
        ["no-main"] => Err(
            "the repository has neither `origin/main` nor `main`, which the format check is \
             measured from"
                .into(),
        ),
        ["no-bundle"] => Err("`git bundle create` failed in the session's tree".into()),
        [head, main, dirty, bytes] if head.chars().all(|c| c.is_ascii_hexdigit()) => {
            if bytes.parse::<u64>().map_or(true, |n| n > MAX_BUNDLE) {
                return Err(format!(
                    "the bundle is {bytes} bytes, over the {MAX_BUNDLE} read out of a session"
                ));
            }
            Ok(Staged {
                head: head.to_string(),
                // One of the two names asked about, never a string of the session's own.
                main: match *main {
                    "refs/remotes/origin/main" => "refs/remotes/origin/main",
                    _ => "refs/heads/main",
                },
                dirty: *dirty == "1",
            })
        }
        _ => Err(format!("git in the session's tree said: {line}")),
    }
}

fn run(backend: &dyn ExecBackend, argv: &[&str]) -> Result<String, String> {
    let out = backend
        .run(&Command {
            argv: argv.iter().map(|a| a.to_string()).collect(),
            cwd: ".".into(),
            env: Vec::new(),
        })
        .map_err(|e| e.to_string())?;
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// One `git` in the daemon's own directory, with nothing inherited that would point it elsewhere.
fn git(dir: &Path, args: &[&str]) -> Result<String, String> {
    let out = std::process::Command::new("git")
        .args(args)
        .current_dir(dir)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|e| format!("git: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "`git {}`: {}",
            args.first().unwrap_or(&""),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}
