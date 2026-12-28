//! Reading a config file back to a session, which is exactly the file minus its credentials.
//! A masked directory is what stops a model editing its own perimeter; this is the door that
//! shows it the file without handing it a key.

use crate::{Format, lookup};

/// What `redact` answered: the bytes to show, and what was done to them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Redacted {
    pub text: String,
    /// How many values were replaced.
    pub count: usize,
    /// One sentence saying what this file holds, for a reader deciding whether to trust it.
    pub note: String,
}

/// `text` with every credential value replaced.
///
/// A TOML file is walked by key, so an array of tokens or an inline table of headers is caught;
/// a file whose keys are not values at all (`permission.json`, `modes.tsv`) is returned as it is,
/// with a note saying that is what happened and why it is safe.
pub fn redact(text: &str, format: Format) -> Result<Redacted, String> {
    match format {
        Format::Toml => redact_toml(text),
        Format::Json => Ok(Redacted {
            text: text.to_string(),
            count: 0,
            note: "shown as written: this file's keys name tools, rules and paths, and the \
                   reference lists no credential among them"
                .into(),
        }),
        Format::Tsv => Ok(Redacted {
            text: text.to_string(),
            count: 0,
            note: "shown as written: this file has no values to be a credential".into(),
        }),
    }
}

const MARK: &str = "\"<redacted>\"";

fn redact_toml(text: &str) -> Result<Redacted, String> {
    // A file that does not parse cannot be redacted by key, and a line pass over it would be a
    // guess about which half of `key = "…" # …` is the value. So it is refused, with the reader's
    // own words so the operator can fix it.
    let mut doc: toml_edit::DocumentMut = text
        .parse()
        .map_err(|e: toml_edit::TomlError| toml_error(text, e.span(), e.message()))?;
    let mut count = 0;
    walk(doc.as_table_mut(), false, &mut count);
    let shown: String = doc
        .to_string()
        .split_inclusive('\n')
        .map(|line| commented_out(line, &mut count))
        .collect();
    Ok(Redacted {
        text: shown,
        count,
        note: if count == 0 {
            "no credential value in this file".into()
        } else {
            format!(
                "{count} credential value{} replaced with {MARK}",
                if count == 1 { "" } else { "s" }
            )
        },
    })
}

/// A comment line that is a setting switched off keeps its credential hidden too: a token moved to
/// a file is often left behind in one.
fn commented_out(line: &str, count: &mut usize) -> String {
    let body = line.trim_start().trim_start_matches('#');
    let lead = &line[..line.len() - body.len()];
    if !lead.contains('#') {
        return line.to_string();
    }
    let Ok(mut doc) = body.parse::<toml_edit::DocumentMut>() else {
        return line.to_string();
    };
    let before = *count;
    walk(doc.as_table_mut(), false, count);
    if *count == before {
        line.to_string()
    } else {
        format!("{lead}{doc}")
    }
}

/// A TOML refusal as a place and a reason. The parser's own `Display` quotes the source line, and
/// in these files that line can hold a credential, so every reader of one words it here.
///
/// A value of the wrong type also gets its key, which the reason alone does not name.
pub fn toml_error(text: &str, span: Option<std::ops::Range<usize>>, message: &str) -> String {
    let why = message.trim().replace('\n', ", ");
    let Some(before) = span.and_then(|s| text.get(..s.start)) else {
        return why;
    };
    let line = before.matches('\n').count() + 1;
    let start = before.rfind('\n').map_or(0, |i| i + 1);
    let column = before[start..].chars().count() + 1;
    // Only a file that parses has a key left of its `=`; in a broken one it can be half a value.
    let key = before[start..]
        .split_once('=')
        .map(|(k, _)| k.trim())
        .filter(|k| {
            !k.is_empty()
                && k.chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
                && text.parse::<toml_edit::DocumentMut>().is_ok()
        })
        .map_or(String::new(), |k| format!(" (`{k}`)"));
    format!("TOML error at line {line}, column {column}{key}: {why}")
}

/// `all` while the walk is inside a table whose values are credentials whatever they are called:
/// an MCP server's `headers`, a boundary's or a perimeter's `env`, where the name IS the point.
fn walk(table: &mut toml_edit::Table, all: bool, count: &mut usize) {
    for (key, item) in table.iter_mut() {
        match item {
            toml_edit::Item::Value(v) => {
                redact_value(v, all || lookup::is_credential(key.get()), count)
            }
            toml_edit::Item::Table(t) => walk(t, all || named_by_credentials(key.get()), count),
            toml_edit::Item::ArrayOfTables(a) => {
                let all = all || named_by_credentials(key.get());
                for t in a.iter_mut() {
                    walk(t, all, count);
                }
            }
            toml_edit::Item::None => {}
        }
    }
}

/// A table whose every value is a credential, whatever the key is called.
fn named_by_credentials(key: &str) -> bool {
    matches!(key, "headers" | "env")
}

fn redact_value(v: &mut toml_edit::Value, all: bool, count: &mut usize) {
    if all {
        let old = v.decor().clone();
        let mut new: toml_edit::Value = MARK.parse().expect("a quoted string is a TOML value");
        *new.decor_mut() = old;
        *v = new;
        *count += 1;
        return;
    }
    if let toml_edit::Value::InlineTable(t) = v {
        for (k, val) in t.iter_mut() {
            let all = named_by_credentials(k.get()) || lookup::is_credential(k.get());
            redact_value(val, all, count);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A provider key and a bearer token are replaced; the comment beside them is not.
    #[test]
    fn the_values_go_and_the_comments_stay() {
        let text = "\
# mine
[deepseek]
key = \"sk-super-secret\"   # from the console

[mcp.search]
url = \"http://127.0.0.1:8931/mcp\"
headers = { Authorization = \"Bearer abc\" }
";
        let r = redact(text, Format::Toml).unwrap();
        assert!(!r.text.contains("sk-super-secret"), "{}", r.text);
        assert!(!r.text.contains("Bearer abc"), "{}", r.text);
        assert!(r.text.contains("# mine"), "{}", r.text);
        assert!(r.text.contains("# from the console"), "{}", r.text);
        assert_eq!(r.count, 2, "{}", r.text);
        assert!(r.note.contains("2 credential values"), "{}", r.note);
    }

    /// A perimeter's env is credentials under names of its own, and a token list is a list.
    #[test]
    fn an_env_table_and_a_list_are_redacted() {
        let text = "\
[perimeter.top-level.env]
GH_TOKEN = { command = \"gh auth token\" }

[perimeter.top-level]
secrets = [\"github\"]
";
        let r = redact(text, Format::Toml).unwrap();
        assert!(!r.text.contains("gh auth token"), "{}", r.text);
        // A secret's NAME is not a secret: which one the seat carries is what a reader asks.
        assert!(r.text.contains("[\"github\"]"), "{}", r.text);
    }

    /// An operator who moves a token to a file comments the old line out, and it is still the token.
    #[test]
    fn a_commented_out_header_is_redacted_and_prose_is_not() {
        let text = "\
[mcp.knowledge]
url = \"https://h/mcp\"
# headers = { Authorization = \"Bearer fake-mcp-token-0123\" }
#Authorization = \"Bearer fake-mcp-token-4567\"
# the key is in the vault
";
        let r = redact(text, Format::Toml).unwrap();
        assert!(!r.text.contains("fake-mcp-token"), "{}", r.text);
        assert!(r.text.contains("# the key is in the vault"), "{}", r.text);
        assert!(r.text.contains("https://h/mcp"), "{}", r.text);
        assert_eq!(r.count, 2, "{}", r.text);
    }

    /// The parser's own message quotes the line it stopped at, which can be the header's.
    #[test]
    fn a_broken_files_refusal_names_the_line_and_never_quotes_it() {
        let text = "[mcp.a]\nurl = \"https://h/mcp\"\n\
                    headers = { Authorization = \"Bearer fake-mcp-token-0123\"\n";
        let shown = redact(text, Format::Toml).unwrap_err();
        let edited = crate::edit::apply(text, &Default::default()).unwrap_err();
        for e in [shown, edited] {
            assert!(!e.contains("fake-mcp-token"), "{e}");
            assert!(e.contains("line 3"), "{e}");
        }
    }

    /// A file that does not parse is refused, because a line pass would guess which half of a
    /// line is the value.
    #[test]
    fn a_broken_file_is_refused_rather_than_guessed_at() {
        let e = redact("key = \"sk-abc\"\noops\n", Format::Toml).unwrap_err();
        assert!(!e.is_empty());
    }
}
