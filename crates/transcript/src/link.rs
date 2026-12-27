//! A link on a todo row, and the short id a row is named by outside its board. One type for the
//! store and the wire: both crates are above this one.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// What a link may point at.
pub const LINK_KINDS: [&str; 4] = ["artifact", "url", "doc", "commit"];

/// How many links one row may carry.
pub const ROW_LINKS_MAX: usize = 8;
const ID_MAX: usize = 200;
const URL_MAX: usize = 2048;
const TITLE_MAX: usize = 200;

/// The artifact tag that names a row: `row:<row id>`.
pub const ROW_TAG: &str = "row:";

/// One link. `kind` is a string so that a kind a newer build added is kept and not lost on the
/// next write of the board.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RowLink {
    pub kind: String,
    /// The artifact's id, the commit's sha, the doc's path.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub url: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub title: String,
}

impl RowLink {
    /// Whether two links point at one thing, whatever their titles say.
    pub fn same_target(&self, other: &RowLink) -> bool {
        self.kind == other.kind
            && if self.id.is_empty() || other.id.is_empty() {
                self.url == other.url
            } else {
                self.id == other.id
            }
    }

    /// The address a terminal or a browser may open. A row can come from anybody, so an address
    /// that is not a plain http(s) one is not an address.
    pub fn web_url(&self) -> Option<&str> {
        web_address(&self.url).then_some(self.url.as_str())
    }

    /// The words a reader sees: the title, else a short name for the target.
    pub fn label(&self) -> String {
        if !self.title.trim().is_empty() {
            return self.title.trim().to_string();
        }
        match self.kind.as_str() {
            "commit" => format!("commit {}", self.id.chars().take(9).collect::<String>()),
            _ if !self.id.is_empty() => self.id.clone(),
            _ => self
                .url
                .split_once("://")
                .map_or(self.url.as_str(), |(_, rest)| rest)
                .to_string(),
        }
    }

    /// Whether the link may be stored; `Err` names the field and what it takes.
    pub fn check(&self) -> Result<(), String> {
        if !LINK_KINDS.contains(&self.kind.as_str()) {
            return Err(format!(
                "`{}` is not a kind of link: `kind` is one of {}",
                self.kind,
                LINK_KINDS.map(|k| format!("`{k}`")).join(", ")
            ));
        }
        for (field, text, max) in [
            ("id", &self.id, ID_MAX),
            ("url", &self.url, URL_MAX),
            ("title", &self.title, TITLE_MAX),
        ] {
            if text.len() > max {
                return Err(format!("`{field}` is at most {max} bytes"));
            }
            if text.chars().any(char::is_control) {
                return Err(format!("`{field}` has a control character in it"));
            }
        }
        if !self.url.is_empty() && !web_address(&self.url) {
            return Err("`url` is an `http` or `https` address with no spaces".to_string());
        }
        match self.kind.as_str() {
            "url" if self.url.is_empty() => Err("a `url` link needs its `url`".to_string()),
            "artifact" if !artifact_id_ok(&self.id) => Err(
                "an `artifact` link needs its `id`, as `artifactd publish` prints it: lowercase \
                 letters, digits, `.`, `_` and `-`"
                    .to_string(),
            ),
            "doc" | "commit" if self.id.trim().is_empty() => Err(format!(
                "a `{}` link needs its `id`: the doc's path, or the commit's sha",
                self.kind
            )),
            _ => Ok(()),
        }
    }
}

fn web_address(url: &str) -> bool {
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"));
    rest.is_some_and(|r| !r.is_empty()) && !url.chars().any(|c| c.is_control() || c.is_whitespace())
}

/// artifactd's own rule for an id.
fn artifact_id_ok(id: &str) -> bool {
    id.len() <= 64
        && id.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
        && id
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || "._-".contains(c))
}

/// A row's id outside its board: `r-` and ten hex digits of the hash of its trimmed words, which
/// are its key on the board. Computed, never stored.
pub fn row_id(content: &str) -> String {
    let digest = Sha256::digest(content.trim().as_bytes());
    let hex: String = digest.iter().take(5).map(|b| format!("{b:02x}")).collect();
    format!("r-{hex}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn link(kind: &str, id: &str, url: &str) -> RowLink {
        RowLink {
            kind: kind.into(),
            id: id.into(),
            url: url.into(),
            title: String::new(),
        }
    }

    #[test]
    fn a_rows_id_is_its_trimmed_words() {
        assert_eq!(row_id("Draft the route"), "r-de05a5c9c9");
        assert_eq!(row_id("  Draft the route\n"), "r-de05a5c9c9");
        assert_ne!(row_id("Draft the routes"), "r-de05a5c9c9");
    }

    #[test]
    fn one_target_is_one_link_whatever_its_title() {
        let mut a = link("artifact", "x", "https://a/x");
        a.title = "X".into();
        assert!(a.same_target(&link("artifact", "x", "")));
        assert!(!a.same_target(&link("artifact", "y", "https://a/x")));
        assert!(!a.same_target(&link("commit", "x", "")));
        assert!(link("url", "", "https://a").same_target(&link("url", "", "https://a")));
    }

    #[test]
    fn only_a_plain_web_address_is_opened() {
        assert!(link("url", "", "https://a/b?c").web_url().is_some());
        for bad in [
            "javascript:x",
            "file:///etc",
            "https://",
            "https://a b",
            "http://a\u{7}",
        ] {
            assert!(link("url", "", bad).web_url().is_none(), "{bad:?}");
        }
    }
}
