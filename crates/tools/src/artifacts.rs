//! The box's artifact server (`artifactd`) as the board sees it: where a report's page is, and
//! which reports name a row. This crate opens no socket; the process that owns the boards reads the
//! server's list and hands it to [`Feed::found`] (`docs/design/board-links.md`).

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use letibot_transcript::link::{ROW_TAG, RowLink};
use serde_json::Value;

/// `[artifacts]` in the user's `leticode.toml`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Settings {
    /// The server the list is read from: `http://host:port[/prefix]`.
    pub url: Option<String>,
    /// What a link built from an artifact's id starts with. `url` when the file does not say.
    pub public_url: Option<String>,
    /// A file holding the server's read token, when it wants one.
    pub read_token_file: Option<PathBuf>,
}

#[derive(Debug, Default, serde::Deserialize)]
struct File {
    #[serde(default)]
    artifacts: Option<toml::Value>,
}

#[derive(Debug, Default, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Table {
    url: Option<String>,
    public_url: Option<String>,
    read_token_file: Option<String>,
}

impl Settings {
    /// The box's settings, from `$LETIBOT_ARTIFACTS_SETTINGS` else the user's `leticode.toml`. No
    /// file and no table is the empty settings: nothing is polled.
    pub fn load() -> Result<Settings, String> {
        let path = std::env::var_os("LETIBOT_ARTIFACTS_SETTINGS")
            .map(PathBuf::from)
            .or_else(crate::lifecycle::config_file);
        let Some(path) = path.filter(|p| p.is_file()) else {
            return Ok(Settings::default());
        };
        let text =
            std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        Settings::parse(&path, &text)
    }

    pub fn parse(path: &Path, text: &str) -> Result<Settings, String> {
        let refuse = |e: toml::de::Error| format!("{}: [artifacts]: {e}", path.display());
        let file: File = toml::from_str(text).map_err(refuse)?;
        let Some(table) = file.artifacts else {
            return Ok(Settings::default());
        };
        let t: Table = table.try_into().map_err(refuse)?;
        let clean = |u: String| u.trim().trim_end_matches('/').to_string();
        let url = t.url.map(clean);
        if let Some(u) = &url
            && !u.starts_with("http://")
        {
            return Err(format!(
                "{}: [artifacts] url {u:?} is not an http:// address: the reader has no TLS, so \
                 name the server on the LAN and give the address people open as `public_url`",
                path.display()
            ));
        }
        Ok(Settings {
            public_url: t.public_url.map(clean).or_else(|| url.clone()),
            url,
            read_token_file: t.read_token_file.map(|p| expand_home(&p)),
        })
    }

    /// The page of the artifact `id`, for a person to open.
    fn page_of(&self, id: &str) -> Option<String> {
        Some(format!("{}/a/{id}", self.public_url.as_deref()?))
    }
}

fn expand_home(p: &str) -> PathBuf {
    match (p.strip_prefix("~/"), std::env::var_os("HOME")) {
        (Some(rest), Some(home)) => PathBuf::from(home).join(rest),
        _ => PathBuf::from(p),
    }
}

/// This process's settings, set once by the binary's own start. A test that installs none reads
/// none of the box's.
static INSTALLED: OnceLock<Settings> = OnceLock::new();

pub fn install(settings: Settings) {
    let _ = INSTALLED.set(settings);
}

/// The page of the artifact `id`, or `None` on a box that says no `public_url`.
pub fn page_of(id: &str) -> Option<String> {
    INSTALLED.get()?.page_of(id)
}

/// Rows a report names, each by its id, with the link the row gets.
pub type Found = Vec<(String, RowLink)>;

/// The last list read: one writer, the poller, and one reader per board.
#[derive(Default)]
pub struct Feed {
    /// The list, and a number that moves when the list does.
    last: Mutex<(u64, Arc<Found>)>,
}

impl Feed {
    /// Whether this list is another than the last one.
    pub fn found(&self, found: Found) -> bool {
        let mut last = self.last.lock().unwrap_or_else(|e| e.into_inner());
        let moved = *last.1 != found;
        if moved {
            *last = (last.0 + 1, Arc::new(found));
        }
        moved
    }

    pub fn last(&self) -> (u64, Arc<Found>) {
        self.last.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

/// The process's feed. Empty until a poller fills it.
pub fn feed() -> &'static Feed {
    static FEED: OnceLock<Feed> = OnceLock::new();
    FEED.get_or_init(Feed::default)
}

/// The links in one `GET /api/artifacts` answer: every `row:<id>` tag, with its artifact. `Err`
/// for an answer that is no list, so a proxy's page does not read as "nothing is linked". An
/// artifact whose link this build would refuse is left out.
pub fn found_in(body: &str) -> Result<Found, String> {
    let v: Value = serde_json::from_str(body).map_err(|e| format!("not JSON: {e}"))?;
    let list = v["artifacts"].as_array().ok_or("no `artifacts` list")?;
    let mut out = Found::new();
    // The server answers newest first; a row fills up in the order its reports were made.
    for a in list.iter().rev() {
        let text = |key: &str| a[key].as_str().unwrap_or_default().to_string();
        let link = RowLink {
            kind: "artifact".into(),
            id: text("id"),
            url: text("url"),
            title: title_of(&text("title")),
        };
        if link.url.is_empty() || link.check().is_err() {
            continue;
        }
        for tag in a["tags"].as_array().into_iter().flatten() {
            if let Some(row) = tag.as_str().and_then(|t| t.strip_prefix(ROW_TAG)) {
                out.push((row.trim().to_string(), link.clone()));
            }
        }
    }
    Ok(out)
}

/// A page's title as a link's: one line, and no longer than a link may carry.
fn title_of(title: &str) -> String {
    let line: String = title
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let mut end = line.len().min(200);
    while !line.is_char_boundary(end) {
        end -= 1;
    }
    line[..end].trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> Result<Settings, String> {
        Settings::parse(Path::new("/box/leticode.toml"), text)
    }

    #[test]
    fn the_table_names_the_server_and_the_address_people_open() {
        assert_eq!(parse("[gc]\n").unwrap(), Settings::default());
        let s = parse("[artifacts]\nurl = \"http://10.0.0.1:8788/\"\n").unwrap();
        assert_eq!(s.page_of("x").as_deref(), Some("http://10.0.0.1:8788/a/x"));
        let s = parse(
            "[artifacts]\nurl = \"http://10.0.0.1:8788\"\npublic_url = \"https://c.example/artifacts/\"\n",
        )
        .unwrap();
        assert_eq!(
            s.page_of("x").as_deref(),
            Some("https://c.example/artifacts/a/x")
        );
        assert!(parse("[artifacts]\nurl = \"https://c.example\"\n").is_err());
        assert!(parse("[artifacts]\nulr = \"http://c.example\"\n").is_err());
    }

    #[test]
    fn a_row_tag_is_a_link_to_its_artifact() {
        let body = serde_json::json!({"artifacts": [
            {"id": "new", "title": "New\u{1b}[31m", "url": "https://c.example/a/new",
             "tags": ["weekly", "row:r-0123456789", "row:r-aaaaaaaaaa"]},
            {"id": "old", "title": "Old", "url": "https://c.example/a/old",
             "tags": ["row:r-0123456789"]},
            {"id": "bad", "title": "Bad", "url": "javascript:x", "tags": ["row:r-0123456789"]},
            {"id": "none", "title": "None", "url": "https://c.example/a/none"},
        ]});
        let found = found_in(&body.to_string()).unwrap();
        let said: Vec<(&str, &str)> = found
            .iter()
            .map(|(row, l)| (row.as_str(), l.id.as_str()))
            .collect();
        assert_eq!(
            said,
            [
                ("r-0123456789", "old"),
                ("r-0123456789", "new"),
                ("r-aaaaaaaaaa", "new"),
            ]
        );
        assert_eq!(found[1].1.title, "New [31m");
        assert!(found_in("<html>").is_err());
        assert!(found_in("{\"error\":\"x\"}").is_err());
    }
}
