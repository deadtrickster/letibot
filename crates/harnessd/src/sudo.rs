//! `sudo` inside a session: the password is asked of the head, never of a tty. A session
//! has no controlling terminal, so every `sudo` it runs dies on *a terminal is required to
//! authenticate*. Three pieces make one work 1.

use crate::file_stamp::{Followed, Stamp, follow as follow_the_file};
use std::path::{Path, PathBuf};

/// Where the pieces are.
#[derive(Debug, Clone)]
pub struct Plumbing {
    /// The helper `sudo`, `ssh` and `git` run.
    pub askpass: PathBuf,
    /// The generic helper (`letibot-secret`), which `askpass` is a thin wrapper over.
    pub secret: PathBuf,
    /// The directory holding the `sudo` shim and the `secret` shim, for the front of `PATH`.
    pub shims: PathBuf,
}

/// The real sudo, found on the pinned `PATH` minus our own shim directory.
fn real_sudo() -> Option<PathBuf> {
    ["/usr/bin/sudo", "/bin/sudo", "/usr/local/bin/sudo"]
        .iter()
        .map(PathBuf::from)
        .find(|p| p.is_file())
}

fn real_ssh() -> Option<PathBuf> {
    ["/usr/bin/ssh", "/bin/ssh", "/usr/local/bin/ssh"]
        .iter()
        .map(PathBuf::from)
        .find(|p| p.is_file())
}

/// The shim directory: `$XDG_RUNTIME_DIR/letibot/shims`, or `letibot-shims`
/// under the temp dir.
fn shim_dir() -> PathBuf {
    match std::env::var_os("XDG_RUNTIME_DIR") {
        Some(d) => PathBuf::from(d).join("letibot").join("shims"),
        None => std::env::temp_dir().join("letibot-shims"),
    }
}

/// Find the helper beside this binary and write the shims. Idempotent; a missing helper or sudo
/// is an error the caller discloses, not a panic.
pub fn install() -> Result<Plumbing, String> {
    let exe = std::env::current_exe().map_err(|e| format!("current_exe: {e}"))?;
    let dir = exe.parent().map(|d| d.to_path_buf()).unwrap_or_default();
    // `$LETIBOT_ASKPASS` names the helper outright (a test binary has none beside it); otherwise
    // it is the `letibot-askpass` link beside this binary, and `letibot-secret` beside it.
    let askpass = match std::env::var_os("LETIBOT_ASKPASS").map(PathBuf::from) {
        Some(p) if p.is_file() => p,
        Some(p) => return Err(format!("$LETIBOT_ASKPASS = {} is not a file", p.display())),
        None => dir.join("letibot-askpass"),
    };
    if !askpass.is_file() {
        return Err(format!(
            "letibot-askpass is not beside {} — install it (`letibot-secret`'s lean build), or \
             link the multicall: ln -s letibot-multi {}/letibot-askpass",
            exe.display(),
            dir.display()
        ));
    }
    // The generic helper is what the `secret` shim runs. Absent is not fatal: the askpass shim
    // still works, and the environment names nothing that is not there.
    let secret = dir.join("letibot-secret");
    let sudo = real_sudo().ok_or_else(|| "no sudo on this box".to_string())?;
    let shims = shim_dir();
    std::fs::create_dir_all(&shims).map_err(|e| format!("{}: {e}", shims.display()))?;
    write_shim(&shims.join("sudo"), &sudo)?;
    write_secret_shim(&shims.join("secret"), &secret)?;
    if let Some(real) = real_ssh() {
        // Always written here, whatever the file did since: this is the door that makes the shims,
        // so a file deleted out of the directory is put back. [`refresh`] is the gated one.
        *SEEN.lock().unwrap_or_else(|e| e.into_inner()) = None;
        let followed = follow(
            &SEEN,
            &shims,
            &real,
            &letibot_tools::remote::hosts_file(),
            &letibot_tools::remote::Paths::from_env(),
        );
        if let Ok(Followed::Refused(why)) = &followed {
            says_kept(why);
        }
        // An `Err` is the caller's to say, with what it costs a session.
        followed?;
    }
    Ok(Plumbing {
        askpass,
        secret,
        shims,
    })
}

/// Bring the ssh shim up to date with `hosts.toml` if the file moved since the shim was last
/// written from it: one `stat` unless it did. The daemon asks this wherever a command is handed
/// the shimmed `PATH` (`HostProcesses::set_keep_shims_fresh`), so a new host needs no restart.
pub fn refresh() {
    let Some(real) = real_ssh() else { return };
    // Nothing was ever installed: [`install`]'s own refusal said why, and there is no shim to keep.
    if SEEN.lock().unwrap_or_else(|e| e.into_inner()).is_none() {
        return;
    }
    match follow(
        &SEEN,
        &shim_dir(),
        &real,
        &letibot_tools::remote::hosts_file(),
        &letibot_tools::remote::Paths::from_env(),
    ) {
        Ok(Followed::Refused(why)) | Err(why) => says_kept(&why),
        Ok(_) => {}
    }
}

/// The process's memory of `hosts.toml` as the ssh shim was last written from it. The shim
/// directory is one per box and every daemon writes it, but each keeps its own stamp: a check
/// that finds the file moved and the shims already current writes nothing.
static SEEN: std::sync::Mutex<Option<Stamp>> = std::sync::Mutex::new(None);

/// Write the ssh half of the shims, `ssh_config` and the `ssh` script that names the hosts, from
/// `hosts_file` as it stands, unless it is what `seen` was last written from. A write the disk
/// refuses leaves `seen` alone, so the next check asks again.
fn follow(
    seen: &std::sync::Mutex<Option<Stamp>>,
    shims: &Path,
    real: &Path,
    hosts_file: &Path,
    paths: &letibot_tools::remote::Paths,
) -> Result<Followed, String> {
    follow_the_file(
        seen,
        hosts_file,
        || read_hosts(hosts_file),
        |hosts| {
            let (config, names) = letibot_tools::remote::client_config(&hosts, paths);
            let file = shims.join("ssh_config");
            if std::fs::read_to_string(&file).ok().as_deref() != Some(config.as_str()) {
                // Whole, through a rename: an `ssh` that starts while this runs reads the old file or the
                // new one, never half of either.
                let tmp = file.with_extension("tmp");
                std::fs::write(&tmp, &config).map_err(|e| format!("{}: {e}", tmp.display()))?;
                std::fs::rename(&tmp, &file).map_err(|e| format!("{}: {e}", file.display()))?;
            }
            write_ssh_shim(&shims.join("ssh"), real, &file, &names)?;
            // scp and sftp run their own compiled-in ssh, never the one on PATH, so each needs
            // the config handed to it - without it lab1x1 answered `scp: Connection closed`.
            for tool in ["scp", "sftp"] {
                let beside = real.with_file_name(tool);
                if beside.is_file() {
                    write_copy_shim(&shims.join(tool), &beside, &file, &names)?;
                }
            }
            Ok(())
        },
    )
}

/// The operator's hosts, or why the file cannot be read as them. A missing file is no hosts, as
/// [`letibot_tools::remote::Hosts::load`] reads it; anything else about the file is its own fault.
fn read_hosts(file: &Path) -> Result<letibot_tools::remote::Hosts, String> {
    let text = match std::fs::read_to_string(file) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(letibot_tools::remote::Hosts::default());
        }
        Err(e) => return Err(format!("{}: {e}", file.display())),
    };
    letibot_tools::remote::Hosts::parse(&text).map_err(|why| format!("{}: {why}", file.display()))
}

/// Say why the shims stay as they are, once per distinct sentence. A broken file is not read
/// again until it moves, so that one is once by construction; a write the disk refuses is retried
/// at the next check, and would otherwise repeat on every one.
fn says_kept(why: &str) {
    letibot_tools::exec::scope::said_once(
        why,
        &format!("{why} — the ssh shim keeps the hosts it had"),
    );
}

/// `secret NAME [for-text]` — the door for anything that is not `sudo`, `ssh` or `git`.
///
/// A shim rather than a shell function: a function needs an rc file read by the shell a session
/// runs, and a session's shell is `sh -c`. `--keep 15m` because a value asked for by name is a
/// value the command expects to reuse; the person still chooses on the card.
fn write_secret_shim(path: &Path, helper: &Path) -> Result<(), String> {
    let body = format!(
        "#!/bin/sh\n\
         # letibot: `secret NAME [for-text]` asks the person for a named secret and prints it.\n\
         # The value goes to this command's stdout and nowhere else.\n\
         [ -n \"$1\" ] || {{ echo \"secret: usage: secret NAME [for-text]\" >&2; exit 2; }}\n\
         exec \"{helper}\" ask --key \"$1\" --keep 15m \\\n\
         \x20 --for \"${{2:-$1}}\" \\\n\
         \x20 ${{SECRET_PROMPT:+--prompt \"$SECRET_PROMPT\"}}\n",
        helper = helper.display()
    );
    write_if_changed(path, &body)
}

fn write_shim(path: &Path, real: &Path) -> Result<(), String> {
    let body = format!(
        "#!/bin/sh\n\
         # letibot: sudo asks the head for the password (SUDO_ASKPASS), never a tty.\n\
         # -n is left alone, so a probe still answers no; everything else gets -A.\n\
         for a in \"$@\"; do\n\
         \x20 case \"$a\" in -n|--non-interactive) exec {real} \"$@\" ;; esac\n\
         done\n\
         exec {real} -A \"$@\"\n",
        real = real.display()
    );
    write_if_changed(path, &body)
}

/// `ssh` to a host from `hosts.toml` connects with its declared key and letibot's known-hosts
/// file, without the operator's `~/.ssh`. Any other destination, git's included, is plain ssh.
fn write_ssh_shim(path: &Path, real: &Path, config: &Path, names: &[String]) -> Result<(), String> {
    let mut body = String::from(
        "#!/bin/sh\n# letibot: a host from hosts.toml connects with its declared key.\n",
    );
    if !names.is_empty() {
        body.push_str(&format!(
            "for a in \"$@\"; do\n\
             \x20 case \"${{a#*@}}\" in {}) exec {real} -F \"{config}\" \"$@\" ;; esac\n\
             done\n",
            names.join("|"),
            real = real.display(),
            config = config.display()
        ));
    }
    body.push_str(&format!("exec {} \"$@\"\n", real.display()));
    write_if_changed(path, &body)
}

/// `scp`/`sftp` naming a host from `hosts.toml` - `lab1x1:/x`, `dead@lab1x1:/x`, or sftp's bare
/// `lab1x1` - reads letibot's ssh config, as [`write_ssh_shim`] does for ssh. Anything else is plain.
fn write_copy_shim(
    path: &Path,
    real: &Path,
    config: &Path,
    names: &[String],
) -> Result<(), String> {
    let mut body = String::from(
        "#!/bin/sh\n# letibot: a host from hosts.toml is copied to and from with its declared key.\n",
    );
    if !names.is_empty() {
        body.push_str(&format!(
            "for a in \"$@\"; do\n\
             \x20 h=\"${{a#*@}}\"; h=\"${{h%%:*}}\"\n\
             \x20 case \"$h\" in {}) exec {real} -F \"{config}\" \"$@\" ;; esac\n\
             done\n",
            names.join("|"),
            real = real.display(),
            config = config.display()
        ));
    }
    body.push_str(&format!("exec {} \"$@\"\n", real.display()));
    write_if_changed(path, &body)
}

/// Write an executable script only when its bytes would change, and do not return until it can
/// be exec'd: "written, chmod'd and renamed into place" is not the same thing, because `execve`
/// answers `ETXTBSY` for a file any process holds open for writing, and this daemon forks
/// constantly.
fn write_if_changed(path: &Path, body: &str) -> Result<(), String> {
    if std::fs::read_to_string(path).ok().as_deref() == Some(body) {
        return Ok(());
    }
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, body).map_err(|e| format!("{}: {e}", tmp.display()))?;
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755))
            .map_err(|e| format!("{}: {e}", tmp.display()))?;
    }
    std::fs::rename(&tmp, path).map_err(|e| format!("{}: {e}", path.display()))?;
    wait_until_executable(path)
}

/// Do not return until `path` can be exec'd: "written, chmod'd and renamed into place" is
/// not the same thing, because `execve` answers `ETXTBSY` for a file any process holds open
/// for writing, and this daemon forks constantly.
fn wait_until_executable(path: &Path) -> Result<(), String> {
    for _ in 0..100 {
        match std::process::Command::new(path)
            .arg("--version")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
        {
            Err(e) if e.kind() == std::io::ErrorKind::ExecutableFileBusy => {
                std::thread::sleep(std::time::Duration::from_millis(20))
            }
            // Whatever it answered, the file was handed to the kernel: that is the proof.
            _ => return Ok(()),
        }
    }
    Err(format!("{} stayed busy for two seconds", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A script this test just wrote, exec'd with no retry of its own
    /// `write_shim` does not return until the file can be exec'd, so a `Text file
    /// busy` here would be that guarantee broken rather than the test being early.
    fn run(cmd: &Path, args: &[&str]) -> std::process::Output {
        std::process::Command::new(cmd)
            .args(args)
            .output()
            .expect("the shim runs")
    }

    #[test]
    fn the_shim_adds_dash_a_and_leaves_a_probe_alone() {
        let d =
            letibot_testenv::temp_dir().join(format!("letibot-sudo-shim-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let fake = d.join("real-sudo");
        letibot_tools::testing::write_stub(&fake, "#!/bin/sh\nprintf '%s\\n' \"$*\"\n");
        let shim = d.join("sudo");
        write_shim(&shim, &fake).unwrap();
        let out = run(&shim, &["apt", "install", "x"]);
        assert_eq!(
            String::from_utf8_lossy(&out.stdout).trim(),
            "-A apt install x"
        );
        let out = run(&shim, &["-n", "true"]);
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "-n true");
        // Idempotent: a second write changes nothing.
        write_shim(&shim, &fake).unwrap();
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn ssh_to_a_declared_host_reads_letibot_config_and_anything_else_is_plain() {
        let d =
            letibot_testenv::temp_dir().join(format!("letibot-ssh-shim-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let fake = d.join("real-ssh");
        letibot_tools::testing::write_stub(&fake, "#!/bin/sh\nprintf '%s\\n' \"$*\"\n");
        let shim = d.join("ssh");
        let cfg = d.join("ssh_config");
        write_ssh_shim(&shim, &fake, &cfg, &["lab2x1".into(), "10.0.0.5".into()]).unwrap();
        let said = |args: &[&str]| {
            String::from_utf8_lossy(&run(&shim, args).stdout)
                .trim()
                .to_string()
        };
        let f = format!("-F {} ", cfg.display());
        assert_eq!(said(&["lab2x1", "true"]), format!("{f}lab2x1 true"));
        assert_eq!(
            said(&["-o", "BatchMode=yes", "dead@lab2x1"]),
            format!("{f}-o BatchMode=yes dead@lab2x1")
        );
        assert_eq!(said(&["10.0.0.5"]), format!("{f}10.0.0.5"));
        assert_eq!(
            said(&["git@github.com", "git-upload-pack"]),
            "git@github.com git-upload-pack"
        );
        assert_eq!(said(&["lab2x1x"]), "lab2x1x");
        write_ssh_shim(&shim, &fake, &cfg, &[]).unwrap();
        assert_eq!(said(&["lab2x1"]), "lab2x1");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn scp_to_or_from_a_declared_host_reads_letibot_config_and_a_local_copy_is_plain() {
        let d =
            letibot_testenv::temp_dir().join(format!("letibot-scp-shim-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let fake = d.join("real-scp");
        letibot_tools::testing::write_stub(&fake, "#!/bin/sh\nprintf '%s\\n' \"$*\"\n");
        let shim = d.join("scp");
        let cfg = d.join("ssh_config");
        write_copy_shim(&shim, &fake, &cfg, &["lab1x1".into()]).unwrap();
        let said = |args: &[&str]| {
            String::from_utf8_lossy(&run(&shim, args).stdout)
                .trim()
                .to_string()
        };
        let f = format!("-F {} ", cfg.display());
        assert_eq!(
            said(&["-q", "lab1x1:/home/dead/bench/a.jsonl", "."]),
            format!("{f}-q lab1x1:/home/dead/bench/a.jsonl .")
        );
        assert_eq!(
            said(&["a.jsonl", "dead@lab1x1:/tmp/"]),
            format!("{f}a.jsonl dead@lab1x1:/tmp/")
        );
        assert_eq!(said(&["a.jsonl", "github.com:/x"]), "a.jsonl github.com:/x");
        assert_eq!(said(&["a.jsonl", "b.jsonl"]), "a.jsonl b.jsonl");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn the_client_config_names_each_host_with_a_key_and_skips_one_without() {
        use letibot_tools::remote::{Hosts, Paths, client_config};
        let home =
            letibot_testenv::temp_dir().join(format!("letibot-ssh-cfg-{}", std::process::id()));
        let paths = Paths::in_home(&home);
        std::fs::create_dir_all(paths.keys()).unwrap();
        std::fs::write(paths.default_key("lab2x1"), "k").unwrap();
        let file = home.join("hosts.toml");
        std::fs::write(
            &file,
            "[host.lab2x1]\nuser = \"dead\"\nroot = \"/build\"\n\
             [host.gone]\nhostname = \"10.0.0.9\"\nroot = \"/build\"\n",
        )
        .unwrap();
        let (text, names) = client_config(&Hosts::load_from(&file), &paths);
        assert_eq!(names, vec!["lab2x1".to_string()]);
        assert!(
            text.starts_with("Host lab2x1\n  HostName lab2x1\n  User dead\n"),
            "{text}"
        );
        let key = paths.default_key("lab2x1");
        assert!(
            text.contains(&format!("IdentityFile \"{}\"", key.display())),
            "{text}"
        );
        assert!(text.contains("StrictHostKeyChecking yes"), "{text}");
        assert!(!text.contains("10.0.0.9"), "{text}");
        let _ = std::fs::remove_dir_all(&home);
    }

    /// A `hosts.toml` naming `names`, each with its key under `paths`, as the operator's file.
    fn hosts_file(paths: &letibot_tools::remote::Paths, names: &[&str]) -> PathBuf {
        std::fs::create_dir_all(paths.config()).unwrap();
        std::fs::create_dir_all(paths.keys()).unwrap();
        let mut text = String::new();
        for n in names {
            std::fs::write(paths.default_key(n), "k").unwrap();
            text.push_str(&format!("[host.{n}]\nuser = \"dead\"\nroot = \"/build\"\n"));
        }
        let file = paths.config().join("hosts.toml");
        std::fs::write(&file, text).unwrap();
        file
    }

    /// Move a file's mtime forward, as a second edit does: two writes in a row usually differ,
    /// but a test must not depend on the clock's resolution.
    fn touch_later(file: &Path) {
        let later = std::time::SystemTime::now() + std::time::Duration::from_secs(10);
        std::fs::OpenOptions::new()
            .write(true)
            .open(file)
            .unwrap()
            .set_times(std::fs::FileTimes::new().set_modified(later))
            .unwrap();
    }

    fn read(path: &Path) -> String {
        std::fs::read_to_string(path).unwrap_or_default()
    }

    /// What the shim handed its `ssh`, one line: the stub above prints its argv.
    fn handed(shim: &Path, args: &[&str]) -> String {
        String::from_utf8_lossy(&run(shim, args).stdout)
            .trim()
            .to_string()
    }

    /// The bug: the ssh shim was written at daemon start and never again, so a host the operator
    /// added under a running session stayed unreachable until a restart. A check is one `stat`.
    #[test]
    fn a_hosts_file_that_moved_is_followed_at_the_next_check() {
        use letibot_tools::remote::Paths;
        let home =
            letibot_testenv::temp_dir().join(format!("letibot-ssh-follow-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        let paths = Paths::in_home(&home);
        let shims = home.join("shims");
        std::fs::create_dir_all(&shims).unwrap();
        let real = home.join("real-ssh");
        letibot_tools::testing::write_stub(&real, "#!/bin/sh\nprintf '%s\\n' \"$*\"\n");
        let seen = std::sync::Mutex::new(None);
        let check = |seen: &std::sync::Mutex<Option<Stamp>>, hosts: &Path| {
            follow(seen, &shims, &real, hosts, &paths)
        };

        // Installed from one host: the config has it, and the shim hands only its name to the config.
        let hosts = hosts_file(&paths, &["one"]);
        assert_eq!(check(&seen, &hosts), Ok(Followed::Written));
        let config = shims.join("ssh_config");
        let ssh = shims.join("ssh");
        assert!(read(&config).starts_with("Host one\n"), "{}", read(&config));
        let to_config = |host: &str| format!("-F {} {host} true", config.display());
        assert_eq!(handed(&ssh, &["one", "true"]), to_config("one"));
        assert_eq!(handed(&ssh, &["two", "true"]), "two true");

        // Nothing moved: the file is not read again and the shims are not touched.
        let before = std::fs::metadata(&config).unwrap().modified().unwrap();
        assert_eq!(check(&seen, &hosts), Ok(Followed::Unchanged));
        assert_eq!(
            std::fs::metadata(&config).unwrap().modified().unwrap(),
            before
        );

        // A second host is added, with the mtime a second edit leaves.
        let hosts = hosts_file(&paths, &["one", "two"]);
        touch_later(&hosts);
        assert_eq!(check(&seen, &hosts), Ok(Followed::Written));
        let text = read(&config);
        assert!(
            text.contains("Host one\n") && text.contains("Host two\n"),
            "{text}"
        );
        assert_eq!(handed(&ssh, &["two", "true"]), to_config("two"));

        // And an edit that keeps the size, `two` renamed: only the mtime moved.
        let sized = std::fs::metadata(&hosts).unwrap().len();
        let hosts = hosts_file(&paths, &["one", "six"]);
        assert_eq!(std::fs::metadata(&hosts).unwrap().len(), sized);
        touch_later(&hosts);
        assert_eq!(check(&seen, &hosts), Ok(Followed::Written));
        let text = read(&config);
        assert!(
            !text.contains("Host two\n") && text.contains("Host six\n"),
            "{text}"
        );
        let _ = std::fs::remove_dir_all(&home);
    }

    /// A file that will not parse is the operator's to fix: the shim keeps the hosts it had, and
    /// the reason belongs to that edit alone - the file is not read again until it moves.
    #[test]
    fn a_hosts_file_that_will_not_parse_keeps_the_last_good_shims() {
        use letibot_tools::remote::Paths;
        let home =
            letibot_testenv::temp_dir().join(format!("letibot-ssh-broken-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        let paths = Paths::in_home(&home);
        let shims = home.join("shims");
        std::fs::create_dir_all(&shims).unwrap();
        let real = home.join("real-ssh");
        letibot_tools::testing::write_stub(&real, "#!/bin/sh\nprintf '%s\\n' \"$*\"\n");
        let seen = std::sync::Mutex::new(None);
        let hosts = hosts_file(&paths, &["one"]);
        follow(&seen, &shims, &real, &hosts, &paths).unwrap();
        let config = shims.join("ssh_config");
        let ssh = shims.join("ssh");
        let good = (read(&config), read(&ssh));
        assert!(good.0.starts_with("Host one\n"), "{}", good.0);

        std::fs::write(&hosts, "[host.one\n").unwrap();
        touch_later(&hosts);
        let refused = follow(&seen, &shims, &real, &hosts, &paths);
        assert!(
            matches!(&refused, Ok(Followed::Refused(why)) if why.contains("hosts.toml") && why.contains("line 1")),
            "{refused:?}"
        );
        assert_eq!((read(&config), read(&ssh)), good);
        // Not again: the broken file is left alone until it moves.
        assert_eq!(
            follow(&seen, &shims, &real, &hosts, &paths),
            Ok(Followed::Unchanged)
        );

        // A missing file is no hosts rather than a fault, as `Hosts::load` reads it.
        std::fs::remove_file(&hosts).unwrap();
        assert_eq!(
            follow(&seen, &shims, &real, &hosts, &paths),
            Ok(Followed::Written)
        );
        assert_eq!(read(&config), "");
        assert_eq!(handed(&ssh, &["one", "true"]), "one true");
        let _ = std::fs::remove_dir_all(&home);
    }
}
