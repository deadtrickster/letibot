//! Reading the shared fixture corpus (`crates/wire/fixtures/corpus.json`). The same manifest is
//! read by letichat's tests, so these readers stay as plain as the TypeScript ones.

use serde_json::Value;

use crate::fence::{self, Found};

/// Goldens write volatile numbers as an unquoted `<name>` after a colon. Each becomes `0`, so the
/// text parses as JSON again.
pub fn normalise_placeholders(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find(":<") {
        out.push_str(&rest[..at + 1]);
        let tail = &rest[at + 2..];
        let len = tail
            .find(|c: char| !(c.is_ascii_lowercase() || c == '_'))
            .unwrap_or(tail.len());
        if len > 0 && tail[len..].starts_with('>') {
            out.push('0');
            rest = &tail[len + 1..];
        } else {
            out.push('<');
            rest = tail;
        }
    }
    out.push_str(rest);
    out
}

/// An SSE golden's assistant content: every chunk's `delta.content`, joined.
pub fn sse_content(text: &str) -> Result<String, String> {
    let mut content = String::new();
    for line in text.lines() {
        let Some(data) = line.strip_prefix("data: ") else {
            continue;
        };
        if data == "[DONE]" {
            continue;
        }
        let chunk: Value = serde_json::from_str(&normalise_placeholders(data))
            .map_err(|e| format!("chunk {data:.60}: {e}"))?;
        for choice in chunk["choices"].as_array().into_iter().flatten() {
            if let Some(s) = choice["delta"]["content"].as_str() {
                content.push_str(s);
            }
        }
    }
    Ok(content)
}

/// A JSON golden's string values, in document order. A leading status line is skipped.
pub fn json_strings(text: &str) -> Result<Vec<String>, String> {
    let start = text.find(['{', '[']).ok_or("no JSON body")?;
    let v: Value =
        serde_json::from_str(&normalise_placeholders(&text[start..])).map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    collect(&v, &mut out);
    Ok(out)
}

fn collect(v: &Value, out: &mut Vec<String>) {
    match v {
        Value::String(s) => out.push(s.clone()),
        Value::Array(a) => a.iter().for_each(|x| collect(x, out)),
        Value::Object(o) => o.values().for_each(|x| collect(x, out)),
        _ => {}
    }
}

/// The fences a golden carries, in order. A stream is one text; a JSON body is scanned string by
/// string, since a fence never spans two values.
pub fn golden_fences(file: &str, text: &str) -> Result<Vec<Found>, String> {
    if file.ends_with(".sse") {
        Ok(fence::scan(&sse_content(text)?))
    } else {
        Ok(json_strings(text)?
            .iter()
            .flat_map(|s| fence::scan(s))
            .collect())
    }
}

/// What is wrong with one found fence against the registry, if anything.
pub fn check_found(found: &Found) -> Result<(), String> {
    let Some(f) = fence::get(&found.name) else {
        return Err(format!("{} is not a registered fence", found.name));
    };
    let body: Value = serde_json::from_str(&normalise_placeholders(&found.body))
        .map_err(|e| format!("{} body: {e}", found.name))?;
    if body[f.version_key] != f.version {
        return Err(format!(
            "{} says version {}, the registry {}",
            found.name, body[f.version_key], f.version
        ));
    }
    if f.name == fence::UI {
        let issues = crate::ui::validate(&body);
        if let Some(first) = issues.first() {
            return Err(format!("{} body: {first}", found.name));
        }
    } else if let Some(ty) = crate::contract::body_of(&found.name) {
        crate::contract::check(ty, &body)?;
    }
    if found.fallback.is_some() != f.fallback {
        return Err(format!(
            "{} fallback present: {}, registry: {}",
            found.name,
            found.fallback.is_some(),
            f.fallback
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn placeholders_become_numbers_and_nothing_else_moves() {
        assert_eq!(
            normalise_placeholders(r#"{"a":<created>,"b":"x:<y>","c":"<z>"}"#),
            r#"{"a":0,"b":"x:0","c":"<z>"}"#
        );
        assert_eq!(normalise_placeholders("a:<b c>"), "a:<b c>");
        assert_eq!(normalise_placeholders(":<"), ":<");
    }

    #[test]
    fn sse_content_joins_deltas_and_skips_done() {
        let text = "data: {\"choices\":[{\"delta\":{\"content\":\"a\"}}],\"created\":<created>}\n\n\
                    data: {\"choices\":[{\"delta\":{}}]}\n\ndata: [DONE]\n";
        assert_eq!(sse_content(text).unwrap(), "a");
    }

    #[test]
    fn json_strings_skip_the_status_line() {
        let s = json_strings("HTTP/1.1 200\n{\"a\":[\"x\",{\"b\":\"y\"}],\"n\":<ts>}").unwrap();
        assert_eq!(s, ["x", "y"]);
    }

    #[test]
    fn a_fence_at_the_wrong_version_is_named() {
        let found = Found {
            name: fence::TOOL.into(),
            body: "{\"version\":2}".into(),
            fallback: Some(String::new()),
        };
        assert!(check_found(&found).unwrap_err().contains("version 2"));
    }
}
