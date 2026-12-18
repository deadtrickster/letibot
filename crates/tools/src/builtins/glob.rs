//! `glob`: list the file paths a pattern matches.
//! A miss says both what a looser pattern would have matched and what the directory really holds,
//! because neither alone corrects the guess.

use serde_json::Value;

use crate::backend::{DirEntry, walk_ignoring};
use crate::runtime::{Invocation, InvokeCtx, Tool};
use crate::schema::{Access, ToolSchema};

use super::pattern::glob_match;
use super::{nearest_listing, render_listing};

pub struct Glob;

impl Tool for Glob {
    fn schema(&self) -> ToolSchema {
        ToolSchema::new(
            "glob",
            "List files whose path matches a glob: `*` within one segment, `**` across \
             segments, `?`, `[a-z]`, `{a,b}`. Give `pattern`; optionally `path` to \
             scope the walk. A pattern that matches nothing comes back with the \
             listing around it and with what a relaxed pattern would have matched, so \
             a wrong guess is corrected in the same call. Files git ignores \
             (`.gitignore`, `.git/info/exclude`, your global excludes) are skipped unless \
             `path` or the pattern's literal directory names them.",
            serde_json::json!({
                "type": "object",
                "properties": {
                    "pattern": {"type": "string", "description": "Glob to match against paths."},
                    "path": {"type": "string", "description": "Directory to walk. Defaults to the session root."},
                    "limit": {"type": "integer", "description": "Most paths to return."}
                },
                "required": ["pattern"]
            }),
            Access::Read,
        )
    }

    fn invoke(&self, ctx: &mut InvokeCtx<'_>, args: &Value) -> Invocation {
        let Some(source) = args.get("pattern").and_then(|v| v.as_str()) else {
            return Invocation::failed(
                "glob needs a pattern",
                "call `glob` again with `pattern` set to the paths you are looking for, \
                 for example `src/**/*.rs`.",
            );
        };
        let scope = args
            .get("path")
            .and_then(|v| v.as_str())
            .unwrap_or(".")
            .to_string();
        let limit = args
            .get("limit")
            .and_then(|v| v.as_i64())
            .filter(|n| *n > 0)
            .map(|n| n as usize)
            .unwrap_or(200);

        // A fenced scope is not an empty directory: a walk whose every `list` refused would
        // report "nothing matched" about a path this session's boundary denies.
        if let Some(why) = ctx.backend.file_refusal(&scope) {
            return Invocation::failed(why, String::new());
        }

        // The pattern's literal directory is a named path, like `path`: `target/debug/*.d`
        // reaches into an ignored tree because it asked to.
        let named = literal_dir(source);
        let (entries, truncated, ignored) = walk_ignoring(
            ctx.backend,
            &scope,
            ctx.limits.max_walk_entries,
            &[scope.as_str(), named.as_str()],
            ctx.backend.home_path().as_deref(),
        );
        if ctx.cancelled() {
            return Invocation::interrupted(format!(
                "the operator stopped this turn while `glob` walked under `{scope}`"
            ));
        }
        ctx.progress(format!("walked {} entries under {scope}", entries.len()));
        let files: Vec<&DirEntry> = entries.iter().filter(|e| !e.is_dir).collect();

        for (pattern, relaxation) in ladder(source) {
            let hits: Vec<&&DirEntry> = files
                .iter()
                .filter(|e| glob_match(&pattern, &e.path))
                .collect();
            if hits.is_empty() {
                continue;
            }
            let mut body = format!("{} path(s) match `{pattern}`:\n", hits.len());
            for e in hits.iter().take(limit) {
                body.push_str(&format!("{} ({})\n", e.path, super::human(e.bytes)));
            }
            if hits.len() > limit {
                body.push_str(&format!("… and {} more\n", hits.len() - limit));
            }
            let mut inv = Invocation::ok(body);
            if let Some(r) = relaxation {
                // A relaxed match must say so, or it reads as an exact one.
                inv = inv.with_note(format!(
                    "`{source}` matched nothing as written. {r}, and that is what the \
                     paths above matched."
                ));
                inv = inv.with_note(surroundings(ctx, source));
            }
            if truncated {
                inv = inv.with_note(format!(
                    "the walk stopped at {} entries; scope it with `path` to see the rest",
                    ctx.limits.max_walk_entries
                ));
            }
            return inv;
        }

        // Nothing matched at any rung, so the surrounding listing is the only
        // answer that can still correct the pattern.
        let mut body = surroundings(ctx, source);
        let tried = ladder(source)
            .iter()
            .skip(1)
            .map(|(p, _)| format!("`{p}`"))
            .collect::<Vec<_>>()
            .join(", ");
        body.push_str(&format!(
            "\n{} file(s) were walked under `{scope}`.{}\n",
            files.len(),
            match tried.is_empty() {
                true => String::new(),
                false => format!(" Relaxations tried: {tried}."),
            }
        ));
        if let Some(n) = ignored.note() {
            body.push_str(&format!("{n}.\n"));
        }
        Invocation::abstained(
            format!("no path matches `{source}`, and no relaxation of it matches either"),
            body,
        )
    }
}

/// The rungs, in order of how much they give up.
fn ladder(source: &str) -> Vec<(String, Option<String>)> {
    let mut out = vec![(source.to_string(), None)];
    let last = source.rsplit('/').next().unwrap_or(source).to_string();

    if !source.starts_with("**/") {
        out.push((
            format!("**/{source}"),
            Some(format!("it was retried at any depth, as `**/{source}`")),
        ));
    }
    if last != source {
        out.push((
            format!("**/{last}"),
            Some(format!(
                "the directory part was dropped and only the file part `{last}` was \
                 matched, at any depth"
            )),
        ));
    }
    if let Some(dot) = last.rfind('.')
        && dot + 1 < last.len()
    {
        let ext = &last[dot + 1..];
        out.push((
            format!("**/*.{ext}"),
            Some(format!(
                "everything with the `.{ext}` extension was listed instead"
            )),
        ));
    }
    let stem: String = last
        .chars()
        .filter(|c| c.is_alphanumeric() || *c == '_' || *c == '-')
        .collect();
    if stem.len() >= 3 {
        out.push((
            format!("**/*{stem}*"),
            Some(format!(
                "`{stem}` was matched as a substring of the file name"
            )),
        ));
    }
    // A rung that spells a pattern already on the ladder walks the tree again for nothing,
    // and is listed twice as a relaxation.
    let mut seen = std::collections::HashSet::new();
    out.retain(|(p, _)| seen.insert(p.clone()));
    out
}

/// The part of a pattern before its first wildcard, cut back to a directory; the whole pattern
/// when it has none, and `.` when nothing is literal.
fn literal_dir(pattern: &str) -> String {
    let literal: String = pattern
        .chars()
        .take_while(|c| !matches!(c, '*' | '?' | '[' | '{'))
        .collect();
    if literal == pattern {
        return pattern.to_string();
    }
    match literal.rfind('/') {
        Some(i) if i > 0 => literal[..i].to_string(),
        _ => ".".to_string(),
    }
}

/// The listing around the pattern's literal prefix: the part before the first
/// wildcard, cut back to a directory.
fn surroundings(ctx: &mut InvokeCtx<'_>, pattern: &str) -> String {
    let literal: String = pattern
        .chars()
        .take_while(|c| !matches!(c, '*' | '?' | '[' | '{'))
        .collect();
    let dir = match literal.rfind('/') {
        Some(i) => literal[..i].to_string(),
        None => ".".to_string(),
    };
    // `nearest_listing` walks up to the deepest ancestor that exists, which is the
    // point: the model guessed `src/parser/` and needs to see what `src` holds.
    let (found, entries) = nearest_listing(ctx.backend, &format!("{dir}/x"));
    let mut out = render_listing(&found, &entries, 60);
    if found != dir && !dir.is_empty() && dir != "." {
        out = format!("`{dir}` does not exist.\n{out}");
    }
    out
}

#[cfg(test)]
mod tests {
    use crate::testing::harness;

    /// The walk honours `.gitignore` from the root, and a pattern whose literal part names the
    /// ignored tree reaches it.
    #[test]
    fn a_gitignored_tree_is_skipped_unless_the_pattern_names_it() {
        let mut h = harness();
        h.write_file(".gitignore", "gen/\n");
        h.write_file("gen/out.qq", "x\n");

        let r = h.call("glob", r#"{"pattern":"**/*.qq"}"#);
        assert!(!r.payload.contains("gen/out.qq"), "{}", r.payload);
        assert!(
            r.payload.contains(
                "1 file(s) ignored by git's ignore rules were not searched (under `gen/`)"
            ),
            "{}",
            r.payload
        );

        let r = h.call("glob", r#"{"pattern":"gen/*.qq"}"#);
        assert!(r.is_grounded(), "{}", r.payload);
        assert!(r.payload.contains("gen/out.qq"), "{}", r.payload);
        let r = h.call("glob", r#"{"pattern":"**/*.qq","path":"gen"}"#);
        assert!(r.payload.contains("gen/out.qq"), "{}", r.payload);
    }

    #[test]
    fn a_hit_lists_the_paths() {
        let mut h = harness();
        let r = h.call("glob", r#"{"pattern":"src/**/*.rs"}"#);
        assert!(r.is_grounded());
        assert!(r.payload.contains("src/lib.rs"), "{}", r.payload);
    }

    #[test]
    fn a_miss_returns_the_surrounding_listing_and_what_would_have_matched() {
        // `src/parser/` does not exist; `src/util/` does.
        let mut h = harness();
        let r = h.call("glob", r#"{"pattern":"src/parser/**/*.rs"}"#);
        assert!(
            r.is_grounded(),
            "a relaxed match is a result: {:?}",
            r.outcome
        );
        let notes = r.notes.join(" ");
        assert!(notes.contains("matched nothing as written"), "{notes}");
        // The surrounding listing came back too, not only the relaxed matches.
        assert!(notes.contains("util"), "{notes}");
        assert!(r.payload.contains(".rs"), "{}", r.payload);
    }

    #[test]
    fn an_extension_nobody_has_abstains_with_the_listing_anyway() {
        let mut h = harness();
        let r = h.call("glob", r#"{"pattern":"**/*.qqq"}"#);
        assert!(!r.is_grounded());
        // Still useful: the listing is in the body.
        assert!(r.payload.contains("src"), "{}", r.payload);
        assert!(r.payload.contains("Relaxations tried"), "{}", r.payload);
    }

    /// A rung that respells the pattern is neither walked nor listed again.
    #[test]
    fn a_relaxation_is_listed_once() {
        let mut h = harness();
        let r = h.call("glob", r#"{"pattern":"**/*.zz"}"#);
        assert!(!r.is_grounded());
        assert_eq!(r.payload.matches("`**/*.zz`").count(), 0, "{}", r.payload);
        assert!(!r.payload.contains("Relaxations tried"), "{}", r.payload);
    }
}
