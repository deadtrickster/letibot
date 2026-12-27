//! `[check]` in the user's `leticode.toml`: the script, its limits and the boxes. Read here, as
//! `[gc]` is, because this crate is below `leticode-config`; a project's table is refused there.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    pub script: PathBuf,
    /// `RCHECK_JOBS` and `RCHECK_NICE`; the script's own defaults when absent.
    pub jobs: Option<u32>,
    pub nice: Option<u32>,
    pub boxes: BTreeMap<String, Target>,
}

/// Where one box is: the address the script connects to and the name its host key is kept under.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    pub ip: String,
    pub alias: String,
}

#[derive(serde::Deserialize)]
struct File {
    check: Option<toml::Value>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct CheckTable {
    script: String,
    jobs: Option<u32>,
    nice: Option<u32>,
    #[serde(default, rename = "box")]
    boxes: BTreeMap<String, BoxTable>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct BoxTable {
    ip: String,
    alias: Option<String>,
}

impl Settings {
    /// `None` when there is no file or no `[check]` in it.
    pub fn load(file: &Path) -> Result<Option<Settings>, String> {
        match std::fs::read_to_string(file) {
            Ok(text) => Settings::parse(file, &text),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(format!("{}: {e}", file.display())),
        }
    }

    pub fn parse(file: &Path, text: &str) -> Result<Option<Settings>, String> {
        let at = |why: String| format!("{}: {why}", file.display());
        let doc: File = toml::from_str(text).map_err(|e| at(e.to_string()))?;
        let Some(table) = doc.check else {
            return Ok(None);
        };
        let table: CheckTable = table.try_into().map_err(|e| at(format!("[check]: {e}")))?;
        let script = crate::lifecycle::expand(&table.script);
        if !script.is_absolute() {
            return Err(at(format!(
                "[check] script {:?} is not an absolute path or one under `~/`",
                table.script
            )));
        }
        let mut boxes = BTreeMap::new();
        for (name, b) in table.boxes {
            let alias = b.alias.unwrap_or_else(|| name.clone());
            // Both become ssh arguments, where a leading dash is an option.
            for word in [&b.ip, &alias] {
                if !plain(word, ".:-_") {
                    return Err(at(format!(
                        "[check.box.{name}]: {word:?} is not a host address or name"
                    )));
                }
            }
            boxes.insert(name, Target { ip: b.ip, alias });
        }
        if boxes.is_empty() {
            return Err(at(
                "[check] names no box; add a [check.box.<name>] with an `ip`".into(),
            ));
        }
        Ok(Some(Settings {
            script,
            jobs: table.jobs,
            nice: table.nice,
            boxes,
        }))
    }
}

/// A word a remote shell and an argv both read as one plain word.
pub fn plain(word: &str, also: &str) -> bool {
    !word.is_empty()
        && !word.starts_with('-')
        && word
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || also.contains(c))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> Result<Option<Settings>, String> {
        Settings::parse(Path::new("leticode.toml"), text)
    }

    #[test]
    fn the_other_tables_of_the_file_are_not_this_readers() {
        assert_eq!(parse("[gc]\nroot = \"/x\"\n"), Ok(None));
        let s = parse(
            "[gc]\nroot = \"/x\"\n[check]\nscript = \"/s\"\n[check.box.a]\nip = \"192.0.2.1\"\n",
        )
        .expect("parses")
        .expect("a table");
        assert_eq!(s.boxes["a"].alias, "a", "the table's name is the alias");
        assert_eq!((s.jobs, s.nice), (None, None));
    }

    /// Each is refused with the table named, never defaulted.
    #[test]
    fn a_table_that_cannot_run_is_refused() {
        for (text, want) in [
            ("[check]\nscript = \"/s\"\n", "names no box"),
            (
                "[check]\nscript = \"s.sh\"\n[check.box.a]\nip = \"h\"\n",
                "absolute",
            ),
            ("[check]\nscript = \"/s\"\njbos = 3\n", "jbos"),
            (
                "[check]\nscript = \"/s\"\n[check.box.a]\nip = \"-oProxyCommand=x\"\n",
                "[check.box.a]",
            ),
        ] {
            let e = parse(text).expect_err(text);
            assert!(e.contains(want), "{text}: {e}");
        }
    }
}
