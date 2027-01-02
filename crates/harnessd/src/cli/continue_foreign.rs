//! `letibot --continue claude-<id>`: the letibot session that continues a Claude Code or opencode
//! conversation - the one that already holds it, or the id of a new one to make.

use letibot_claude::SessionMeta;
use letibot_tokencore::store::StoredSession;

/// What the launcher opens: an existing session, or a fresh id whose open imports the conversation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Target {
    pub id: String,
    pub fresh: bool,
    /// The folder it opens in: the session's own, or the transcript's `cwd`; empty is "here".
    pub folder: String,
    pub title: String,
}

impl Target {
    /// The launcher's line: `open|new`, id, title, folder, tab-separated.
    pub(crate) fn line(&self) -> String {
        let clean = |s: &str| s.replace(['\t', '\n', '\r'], " ");
        format!(
            "{}\t{}\t{}\t{}",
            if self.fresh { "new" } else { "open" },
            self.id,
            clean(&self.title),
            clean(&self.folder)
        )
    }
}

/// Which tool a `--continue` word names, and the id or prefix after the mark.
pub(crate) enum Word<'a> {
    Claude(&'a str),
    Opencode(&'a str),
    Codex(&'a str),
}

pub(crate) fn parse(word: &str) -> Option<Word<'_>> {
    let w = word.trim();
    for p in ["claude-", "cc-"] {
        if let Some(rest) = w.strip_prefix(p) {
            return Some(Word::Claude(rest));
        }
    }
    for p in ["opencode-", "oc-"] {
        if let Some(rest) = w.strip_prefix(p) {
            return Some(Word::Opencode(rest));
        }
    }
    for p in ["codex-", "cx-"] {
        if let Some(rest) = w.strip_prefix(p) {
            return Some(Word::Codex(rest));
        }
    }
    None
}

/// The session continuing Claude Code conversation `typed` (a whole id or a unique prefix): a
/// `claude-<id>` session, else one switched to `claude#<id>`, else a `cc-<id>` import; else a new
/// `claude-<id>`. An unknown or ambiguous id is refused with the transcripts it could have meant.
pub(crate) fn claude_target(
    transcripts: &[SessionMeta],
    stored: &[StoredSession],
    typed: &str,
    dir: &std::path::Path,
) -> Result<Target, String> {
    let want = typed.trim().to_ascii_lowercase();
    if !letibot_claude::is_session_id(&want) {
        return Err(no_transcript(&want, transcripts, dir));
    }
    let meta = match transcripts.iter().find(|m| m.id == want) {
        Some(m) => m,
        None => {
            let hits: Vec<&SessionMeta> = transcripts
                .iter()
                .filter(|m| m.id.starts_with(&want))
                .collect();
            match hits.as_slice() {
                [one] => *one,
                [] => return Err(no_transcript(&want, transcripts, dir)),
                many => {
                    let lines: Vec<String> = many
                        .iter()
                        .take(10)
                        .map(|m| format!("  {}", m.line()))
                        .collect();
                    return Err(format!(
                        "`{want}` begins {} Claude Code conversations; type more of the id:\n{}",
                        many.len(),
                        lines.join("\n")
                    ));
                }
            }
        }
    };
    let id = meta.id.as_str();
    let continued = format!("{}{id}", letibot_claude::CONTINUE_PREFIX);
    let switched = |s: &&StoredSession| {
        s.provider_choice
            .as_deref()
            .and_then(crate::claude_engine::Choice::parse)
            .and_then(|c| c.session)
            .is_some_and(|c| c == id)
    };
    let imported = format!("cc-{id}");
    let mut by_choice: Vec<&StoredSession> = stored.iter().filter(switched).collect();
    by_choice.sort_by_key(|s| std::cmp::Reverse(s.last_activity_ms));
    let held = stored
        .iter()
        .find(|s| s.id == continued)
        .or_else(|| by_choice.first().copied())
        .or_else(|| stored.iter().find(|s| s.id == imported));
    if let Some(s) = held {
        return Ok(Target {
            id: s.id.clone(),
            fresh: false,
            folder: super::session_workspace_canon(s)
                .to_string_lossy()
                .into_owned(),
            title: s
                .title
                .clone()
                .filter(|t| !t.trim().is_empty())
                .unwrap_or_else(|| s.id.clone()),
        });
    }
    let folder = meta
        .cwd
        .clone()
        .filter(|c| std::path::Path::new(c).is_dir())
        .unwrap_or_default();
    let title = meta
        .title
        .clone()
        .filter(|t| !t.trim().is_empty())
        .unwrap_or_else(|| meta.first.chars().take(60).collect());
    Ok(Target {
        id: continued,
        fresh: true,
        folder,
        title,
    })
}

/// No transcript answers to `want`: the closest ones by shared prefix, then the newest, in the
/// listing's own lines.
fn no_transcript(want: &str, transcripts: &[SessionMeta], dir: &std::path::Path) -> String {
    if transcripts.is_empty() {
        return format!(
            "no Claude Code conversation `{want}`: there are no transcripts under {}",
            dir.display()
        );
    }
    let shared = |id: &str| {
        id.bytes()
            .zip(want.bytes())
            .take_while(|(a, b)| a == b)
            .count()
    };
    let mut ranked: Vec<&SessionMeta> = transcripts.iter().collect();
    // `sessions()` is newest first, and a stable sort keeps that order within one prefix length.
    ranked.sort_by_key(|m| std::cmp::Reverse(shared(&m.id)));
    let lines: Vec<String> = ranked
        .iter()
        .take(8)
        .map(|m| format!("  {}", m.line()))
        .collect();
    format!(
        "no Claude Code conversation `{want}` under {}. The closest:\n{}\n`letibot --list-claude` \
         lists all {}.",
        dir.display(),
        lines.join("\n"),
        transcripts.len()
    )
}

/// The session continuing Codex rollout `typed` (a whole uuid or a unique prefix): a
/// `codex-<id>` session, else one switched to `codex#<id>`, else a `cx-<id>` import; else a new
/// `codex-<id>`. An unknown or ambiguous id is refused with the rollouts it could have meant.
pub(crate) fn codex_target(
    transcripts: &[letibot_codex::SessionMeta],
    stored: &[StoredSession],
    typed: &str,
    home: &std::path::Path,
) -> Result<Target, String> {
    let want = typed.trim().to_ascii_lowercase();
    if !letibot_codex::is_session_id(&want) {
        return Err(no_codex_transcript(&want, transcripts, home));
    }
    let meta = match transcripts.iter().find(|m| m.id == want) {
        Some(m) => m,
        None => {
            let hits: Vec<&letibot_codex::SessionMeta> = transcripts
                .iter()
                .filter(|m| m.id.starts_with(&want))
                .collect();
            match hits.as_slice() {
                [one] => *one,
                [] => return Err(no_codex_transcript(&want, transcripts, home)),
                many => {
                    let lines: Vec<String> = many
                        .iter()
                        .take(10)
                        .map(|m| format!("  {}", m.line()))
                        .collect();
                    return Err(format!(
                        "`{want}` begins {} Codex rollouts; type more of the id:\n{}",
                        many.len(),
                        lines.join("\n")
                    ));
                }
            }
        }
    };
    let id = meta.id.as_str();
    let continued = format!("{}{id}", letibot_codex::CONTINUE_PREFIX);
    let switched = |s: &&StoredSession| {
        s.provider_choice
            .as_deref()
            .and_then(crate::codex_engine::Choice::parse)
            .and_then(|c| c.thread)
            .is_some_and(|c| c == id)
    };
    let imported = format!("{}{id}", letibot_codex::IMPORT_PREFIX);
    let mut by_choice: Vec<&StoredSession> = stored.iter().filter(switched).collect();
    by_choice.sort_by_key(|s| std::cmp::Reverse(s.last_activity_ms));
    let held = stored
        .iter()
        .find(|s| s.id == continued)
        .or_else(|| by_choice.first().copied())
        .or_else(|| stored.iter().find(|s| s.id == imported));
    if let Some(s) = held {
        return Ok(Target {
            id: s.id.clone(),
            fresh: false,
            folder: super::session_workspace_canon(s)
                .to_string_lossy()
                .into_owned(),
            title: s
                .title
                .clone()
                .filter(|t| !t.trim().is_empty())
                .unwrap_or_else(|| s.id.clone()),
        });
    }
    let folder = meta
        .cwd
        .clone()
        .filter(|c| std::path::Path::new(c).is_dir())
        .unwrap_or_default();
    let title: String = meta.first.chars().take(60).collect();
    Ok(Target {
        id: continued,
        fresh: true,
        folder,
        title,
    })
}

/// No rollout answers to `want`: the closest ones by shared prefix, then the newest, in the
/// listing's own lines.
fn no_codex_transcript(
    want: &str,
    transcripts: &[letibot_codex::SessionMeta],
    home: &std::path::Path,
) -> String {
    if transcripts.is_empty() {
        return format!(
            "no Codex rollout `{want}`: there are no rollouts under {}",
            home.display()
        );
    }
    let shared = |id: &str| {
        id.bytes()
            .zip(want.bytes())
            .take_while(|(a, b)| a == b)
            .count()
    };
    let mut ranked: Vec<&letibot_codex::SessionMeta> = transcripts.iter().collect();
    // `sessions()` is newest first, and a stable sort keeps that order within one prefix length.
    ranked.sort_by_key(|m| std::cmp::Reverse(shared(&m.id)));
    let lines: Vec<String> = ranked
        .iter()
        .take(8)
        .map(|m| format!("  {}", m.line()))
        .collect();
    format!(
        "no Codex rollout `{want}` under {}. The closest:\n{}\n`letibot --list-codex` lists all {}.",
        home.display(),
        lines.join("\n"),
        transcripts.len()
    )
}

/// The session continuing opencode session `typed`: an `oc-<id>` import already in the store, else
/// a new one. opencode has no engine here, so its turns run on letibot's own model.
pub(crate) fn opencode_target(stored: &[StoredSession], typed: &str) -> Result<Target, String> {
    let want = typed.trim();
    let id = format!("oc-{want}");
    if let Some(s) = stored.iter().find(|s| s.id == id) {
        return Ok(Target {
            id: s.id.clone(),
            fresh: false,
            folder: super::session_workspace_canon(s)
                .to_string_lossy()
                .into_owned(),
            title: s.title.clone().unwrap_or_else(|| s.id.clone()),
        });
    }
    let db =
        letibot_opencode::default_db_path().ok_or("no $HOME, so no opencode database to read")?;
    let src = letibot_opencode::Source::open(&db).map_err(|e| e.to_string())?;
    let tree = src.tree(want).map_err(|e| {
        format!("{e}\nopencode ids are typed whole: `opencode session list` lists them")
    })?;
    let folder = Some(tree.root.directory.clone())
        .filter(|d| std::path::Path::new(d).is_dir())
        .unwrap_or_default();
    Ok(Target {
        id,
        fresh: true,
        folder,
        title: tree.root.title.clone(),
    })
}

/// The imported session `word` names, for `--forget`: a `claude-<id>` or `cc-<id>` session for a
/// Claude Code word, an `oc-<id>` one for opencode, by the whole id or a unique prefix. A session
/// only switched onto the conversation is letibot's own and is never a candidate.
pub(crate) fn forget_target(stored: &[StoredSession], word: &str) -> Result<String, String> {
    let (marks, typed): (&[&str], &str) = match parse(word) {
        Some(Word::Claude(t)) => (&["claude-", "cc-"], t),
        Some(Word::Opencode(t)) => (&["oc-"], t),
        Some(Word::Codex(t)) => (&["codex-", "cx-"], t),
        None => {
            return Err(format!(
                "`{word}` names no imported conversation: `claude-<id>`, `cc-<id>`, \
                 `opencode-<id>`, `oc-<id>`, `codex-<id>` or `cx-<id>`"
            ));
        }
    };
    let want = typed.trim().to_ascii_lowercase();
    let of = |s: &StoredSession| {
        marks
            .iter()
            .find_map(|m| s.id.strip_prefix(m))
            .map(str::to_ascii_lowercase)
    };
    let exact: Vec<&StoredSession> = stored
        .iter()
        .filter(|s| of(s).is_some_and(|id| id == want))
        .collect();
    let hits: Vec<&StoredSession> = if exact.is_empty() && !want.is_empty() {
        stored
            .iter()
            .filter(|s| of(s).is_some_and(|id| id.starts_with(&want)))
            .collect()
    } else {
        exact
    };
    match hits.as_slice() {
        [one] => Ok(one.id.clone()),
        [] => Err(format!(
            "no imported session holds `{word}`: nothing to forget. `letibot --continue {word}` \
             imports it."
        )),
        many => Err(format!(
            "`{word}` names {} imported sessions; type more of the id:\n{}",
            many.len(),
            many.iter()
                .map(|s| format!("  {}", s.id))
                .collect::<Vec<_>>()
                .join("\n")
        )),
    }
}

/// Whether a foreign transcript was written after its session last was: what was said there
/// since is not in letibot's copy. A minute of slack covers the session's own last write.
pub(crate) fn grown_since(meta: &SessionMeta, session: &StoredSession) -> bool {
    grown_at(meta.mtime_ms, session)
}

/// The same fact for a Codex rollout, whose listing carries the same `mtime_ms`.
pub(crate) fn grown_since_codex(
    meta: &letibot_codex::SessionMeta,
    session: &StoredSession,
) -> bool {
    grown_at(meta.mtime_ms, session)
}

fn grown_at(mtime_ms: u64, session: &StoredSession) -> bool {
    mtime_ms as i64 > session.last_activity_ms.max(session.created_ms) + 60_000
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "e90320f4-b550-4aa0-aa11-1c2673df88e8";
    const TWIN: &str = "e9aa0000-0000-4000-8000-000000000001";

    fn meta(id: &str, cwd: &str) -> SessionMeta {
        SessionMeta {
            id: id.into(),
            project: "-w".into(),
            path: format!("/x/{id}.jsonl").into(),
            cwd: Some(cwd.into()),
            git_branch: None,
            model: None,
            version: None,
            title: Some("mac build".into()),
            first: "hello".into(),
            bytes: 10,
            mtime_ms: 1,
        }
    }

    fn stored(rows: &[(&str, Option<&str>)]) -> Vec<StoredSession> {
        use letibot_tokencore::store::{SessionRecord, Store};
        let s = Store::open_in_memory().unwrap();
        for (id, choice) in rows {
            s.put_session(&SessionRecord {
                id: (*id).into(),
                title: Some(format!("t-{id}")),
                model_id: "m".into(),
                dialect_sha: "d".into(),
                workspace_root: "/w".into(),
                owner: "op".into(),
                role: None,
                approvers: vec![],
                parent_session_id: None,
            })
            .unwrap();
            if let Some(c) = choice {
                s.set_provider_choice(id, Some(c)).unwrap();
            }
        }
        s.list_sessions().unwrap()
    }

    fn target(stored: &[StoredSession], typed: &str) -> Result<Target, String> {
        let here = std::env::temp_dir();
        let list = [
            meta(ID, &here.to_string_lossy()),
            meta(TWIN, "/gone/folder"),
        ];
        claude_target(&list, stored, typed, std::path::Path::new("/p"))
    }

    #[test]
    fn a_whole_id_or_a_unique_prefix_makes_a_claude_session_in_the_transcripts_folder() {
        let t = target(&[], ID).unwrap();
        assert_eq!(t.id, format!("claude-{ID}"));
        assert!(t.fresh);
        assert_eq!(t.folder, std::env::temp_dir().to_string_lossy());
        assert_eq!(t.title, "mac build");
        assert_eq!(target(&[], "E9032").unwrap(), t, "a prefix, any case");
        assert_eq!(
            target(&[], TWIN).unwrap().folder,
            "",
            "a gone cwd opens here"
        );
    }

    #[test]
    fn the_session_that_already_holds_the_conversation_is_reopened() {
        let ours = stored(&[
            (format!("claude-{ID}").as_str(), None),
            (format!("cc-{ID}").as_str(), None),
        ]);
        let t = target(&ours, "e903").unwrap();
        assert_eq!(
            (t.id.as_str(), t.fresh),
            (format!("claude-{ID}").as_str(), false)
        );

        let switched = stored(&[
            (format!("cc-{ID}").as_str(), None),
            ("s-1", Some(format!("claude/opus#{ID}").as_str())),
        ]);
        assert_eq!(target(&switched, ID).unwrap().id, "s-1");

        let imported = stored(&[
            (format!("cc-{ID}").as_str(), None),
            ("s-2", Some("deepseek")),
        ]);
        assert_eq!(target(&imported, ID).unwrap().id, format!("cc-{ID}"));
    }

    #[test]
    fn an_unknown_or_ambiguous_id_lists_the_transcripts_it_could_mean() {
        let e = target(&[], "e9").unwrap_err();
        assert!(
            e.contains("begins 2") && e.contains(ID) && e.contains(TWIN),
            "{e}"
        );
        let e = target(&[], "e90399").unwrap_err();
        assert!(e.contains("no Claude Code conversation `e90399`"), "{e}");
        assert!(
            e.contains(&format!("cc-{ID}")),
            "the closest is listed: {e}"
        );
        assert!(e.contains("--list-claude"), "{e}");
        let e = target(&[], "../etc").unwrap_err();
        assert!(e.contains("no Claude Code conversation"), "{e}");
    }

    #[test]
    fn forget_names_only_an_imported_session() {
        let ours = stored(&[
            (format!("claude-{ID}").as_str(), None),
            (format!("cc-{TWIN}").as_str(), None),
            ("s-1", Some(format!("claude/opus#{ID}").as_str())),
            ("oc-ses_1", None),
        ]);
        assert_eq!(
            forget_target(&ours, &format!("cc-{ID}")).unwrap(),
            format!("claude-{ID}")
        );
        assert_eq!(
            forget_target(&ours, "claude-E9032").unwrap(),
            format!("claude-{ID}")
        );
        assert_eq!(
            forget_target(&ours, "cc-e9aa").unwrap(),
            format!("cc-{TWIN}")
        );
        assert!(
            forget_target(&ours, "claude-e9")
                .unwrap_err()
                .contains("names 2")
        );
        assert_eq!(forget_target(&ours, "oc-ses_1").unwrap(), "oc-ses_1");
        let none = forget_target(
            &stored(&[("s-1", Some(format!("claude#{ID}").as_str()))]),
            ID,
        );
        assert!(
            none.is_err(),
            "a bare word or a switched session is not an import"
        );
    }

    #[test]
    fn a_transcript_written_after_the_session_last_was_has_grown() {
        let ours = stored(&[(format!("claude-{ID}").as_str(), None)]);
        let s = &ours[0];
        let mut m = meta(ID, "/w");
        m.mtime_ms = s.last_activity_ms.max(s.created_ms) as u64 + 30_000;
        assert!(!grown_since(&m, s), "the session's own last write");
        m.mtime_ms += 3_600_000;
        assert!(grown_since(&m, s), "an hour of Claude Code after it");
    }

    #[test]
    fn the_word_names_the_tool() {
        assert!(matches!(parse("claude-ab"), Some(Word::Claude("ab"))));
        assert!(matches!(parse("cc-ab"), Some(Word::Claude("ab"))));
        assert!(matches!(
            parse("opencode-ses_1"),
            Some(Word::Opencode("ses_1"))
        ));
        assert!(matches!(parse("oc-ses_1"), Some(Word::Opencode("ses_1"))));
        assert!(parse("s-123").is_none());
    }

    #[test]
    fn a_codex_word_continues_a_rollout_and_forgets_only_an_import() {
        assert!(matches!(parse("codex-ab"), Some(Word::Codex("ab"))));
        assert!(matches!(parse("cx-ab"), Some(Word::Codex("ab"))));

        let here = std::env::temp_dir();
        let meta = |id: &str, cwd: &str| letibot_codex::SessionMeta {
            id: id.into(),
            path: format!("/x/rollout-{id}.jsonl").into(),
            cwd: Some(cwd.into()),
            first: "hello".into(),
            ..Default::default()
        };
        let list = [
            meta(ID, &here.to_string_lossy()),
            meta(TWIN, "/gone/folder"),
        ];
        let home = std::path::Path::new("/x");

        let fresh = codex_target(&list, &[], "E9032", home).unwrap();
        assert_eq!(fresh.id, format!("codex-{ID}"));
        assert!(fresh.fresh);
        assert_eq!(fresh.folder, here.to_string_lossy());
        assert_eq!(fresh.title, "hello");
        assert_eq!(
            codex_target(&list, &[], TWIN, home).unwrap().folder,
            "",
            "a gone cwd opens here"
        );

        let ours = stored(&[(format!("codex-{ID}").as_str(), None)]);
        let again = codex_target(&list, &ours, ID, home).unwrap();
        assert_eq!(
            (again.id.as_str(), again.fresh),
            (format!("codex-{ID}").as_str(), false)
        );

        let imported = stored(&[(format!("cx-{ID}").as_str(), None)]);
        assert_eq!(
            codex_target(&list, &imported, ID, home).unwrap().id,
            format!("cx-{ID}")
        );

        // A session switched onto the rollout names Codex's own thread id.
        let switched = stored(&[("s-9", Some(format!("codex#{ID}").as_str()))]);
        assert_eq!(codex_target(&list, &switched, ID, home).unwrap().id, "s-9");

        let err = codex_target(&list, &[], "dead", home).unwrap_err();
        assert!(err.contains("--list-codex"), "{err}");
        let err = codex_target(&[], &[], "beef", home).unwrap_err();
        assert!(err.contains("there are no rollouts"), "{err}");

        let forgivable = stored(&[
            (format!("codex-{ID}").as_str(), None),
            (format!("cx-{TWIN}").as_str(), None),
        ]);
        assert_eq!(
            forget_target(&forgivable, &format!("cx-{ID}")).unwrap(),
            format!("codex-{ID}")
        );
        assert!(
            forget_target(&forgivable, "codex-c")
                .unwrap_err()
                .contains("nothing to forget"),
            "a word that marks no import is not a candidate"
        );
    }
}
