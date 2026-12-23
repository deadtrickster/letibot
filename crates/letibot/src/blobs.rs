//! `letibot blobs` - the box's blob store under the data directory.

use std::process::ExitCode;

const USAGE: &str = "\
letibot blobs migrate [--remove]
  Hash every spill file under `<data dir>/spills` (each project's directory, the older
  per-session ones and any `--spill-dir` root a daemon recorded) into `<data dir>/blobs`. No row
  is rewritten: a row's 16-hex hash still reads, from the old file or from its blob.

  --remove   delete each old file once its blob re-hashes to the same id

  example:
    letibot blobs migrate
    letibot blobs migrate --remove";

pub fn run(args: &[String]) -> ExitCode {
    let mut remove = false;
    let mut verb = None;
    for a in args {
        match a.as_str() {
            "--help" | "-h" => {
                println!("{USAGE}");
                return ExitCode::SUCCESS;
            }
            "--remove" => remove = true,
            "migrate" if verb.is_none() => verb = Some("migrate"),
            other => {
                eprintln!("letibot blobs: unexpected `{other}`\n\n{USAGE}");
                return ExitCode::from(2);
            }
        }
    }
    if verb.is_none() {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    }
    let data = letibot_tools::lifecycle::data_dir();
    let store = letibot_blob::Store::open(data.join(letibot_blob::DIR));
    let done =
        letibot_tools::spill::migrate(&data.join(letibot_tools::spill::SPILLS_DIR), &store, remove);
    println!(
        "{} spill file(s), {} bytes, into {}: {} already there, {} old file(s) removed",
        done.files,
        done.bytes,
        store.root().display(),
        done.present,
        done.removed
    );
    for (path, why) in &done.failed {
        eprintln!("  not moved: {} - {why}", path.display());
    }
    if done.failed.is_empty() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}
