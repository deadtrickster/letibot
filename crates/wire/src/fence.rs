//! Fences: the structured blocks head-api writes into a chat's markdown. A client that knows the
//! name draws the JSON; one that does not reads the fallback or sees a json code block.
//!
//! A version moves only when a key changes meaning (`docs/protocol/versioning.md` PROPOSED 4).

pub const CARD: &str = "letibot-card";
pub const TOOL: &str = "letibot-tool";
pub const FILES: &str = "letibot-files";
pub const NOTICE: &str = "letibot-notice";
pub const MEDIA: &str = "letibot-media";
pub const DELIVERY: &str = "letibot-delivery";
pub const UI: &str = "letibot-ui";

pub const CARD_VERSION: u64 = 1;
/// 1, not 2: the bump was reverted so deployed chats keep parsing it.
pub const TOOL_VERSION: u64 = 1;
pub const FILES_VERSION: u64 = 1;
pub const NOTICE_VERSION: u64 = 1;
pub const MEDIA_VERSION: u64 = 1;
pub const DELIVERY_VERSION: u64 = 1;
/// The component language's version (`crate::ui::UI_VERSION`), carried as the body's `ui` key.
pub const UI_VERSION: u64 = crate::ui::UI_VERSION;

pub const FALLBACK_START: &str = "<!-- letibot:fallback:start -->";
pub const FALLBACK_END: &str = "<!-- letibot:fallback:end -->";

/// One fence as the contract states it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Fence {
    pub name: &'static str,
    pub version: u64,
    /// Followed by the markdown fallback between [`FALLBACK_START`] and [`FALLBACK_END`].
    pub fallback: bool,
    /// Sent only to a chat that names it in the request's `letibot.fences`; any other chat gets
    /// the fallback text alone. A fence newer than deployed chats starts out this way.
    pub opt_in: bool,
    /// The route names and pushes whose bodies may carry it.
    pub carried_by: &'static [&'static str],
    /// Where it stands in a stream, in words.
    pub position: &'static str,
    /// The body key that carries `version`: `version`, except a component document's `ui`.
    pub version_key: &'static str,
}

/// Every fence head-api writes. `/v1/info`'s `fences`, the TypeScript constants and the corpus
/// check all read this table.
pub const FENCES: &[Fence] = &[
    Fence {
        name: TOOL,
        version: TOOL_VERSION,
        fallback: true,
        opt_in: false,
        carried_by: &["chat.completions", "sessions.history", "child.transcript"],
        position: "once per tool call, in the assistant's content",
        version_key: "version",
    },
    Fence {
        name: CARD,
        version: CARD_VERSION,
        fallback: true,
        opt_in: false,
        carried_by: &["chat.completions", "sessions.history", "notify"],
        position: "one own card, ending the stream",
        version_key: "version",
    },
    Fence {
        name: FILES,
        version: FILES_VERSION,
        fallback: true,
        opt_in: false,
        carried_by: &["chat.completions"],
        position: "once, after the turn's last text, only if the turn changed a file",
        version_key: "version",
    },
    Fence {
        name: NOTICE,
        version: NOTICE_VERSION,
        fallback: false,
        opt_in: false,
        carried_by: &["chat.completions"],
        position: "one provider trouble, on its own paragraph, never ending the stream",
        version_key: "version",
    },
    Fence {
        name: MEDIA,
        version: MEDIA_VERSION,
        fallback: true,
        opt_in: true,
        carried_by: &["chat.completions"],
        position: "once, right after the tool fence of the call that made it",
        version_key: "version",
    },
    Fence {
        name: DELIVERY,
        version: DELIVERY_VERSION,
        fallback: false,
        opt_in: false,
        carried_by: &["chat.completions"],
        position: "the first paragraph of a steer's own stream, and only there",
        version_key: "version",
    },
    Fence {
        name: UI,
        version: UI_VERSION,
        fallback: true,
        opt_in: true,
        carried_by: &["chat.completions"],
        position: "anywhere in the assistant's content, one component document per fence",
        version_key: "ui",
    },
];

/// The request's JSON names `fence` in `letibot.fences`.
pub fn requested(body: &serde_json::Value, fence: &str) -> bool {
    body.pointer(REQUEST_FENCES)
        .and_then(serde_json::Value::as_array)
        .is_some_and(|fences| fences.iter().any(|f| f.as_str() == Some(fence)))
}

/// Where a chat request lists the opt-in fences it reads.
pub const REQUEST_FENCES: &str = "/letibot/fences";

pub fn get(name: &str) -> Option<&'static Fence> {
    FENCES.iter().find(|f| f.name == name)
}

/// A fence with its fallback: the bytes a client parses, then the line one that does not reads.
pub fn block(name: &str, body: &str, fallback: &str) -> String {
    format!("```{name}\n{body}\n```\n{FALLBACK_START}\n{fallback}\n{FALLBACK_END}")
}

/// A fence with no fallback, for blocks a client may ignore whole.
pub fn bare(name: &str, body: &str) -> String {
    format!("```{name}\n{body}\n```")
}

/// One fence found in text: its name, its JSON body as written, and the fallback when present.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    pub name: String,
    pub body: String,
    pub fallback: Option<String>,
}

/// Every `letibot-*` fence in `text`, in order. The reader the corpus checks the goldens with,
/// matching the shape [`block`] and [`bare`] write.
pub fn scan(text: &str) -> Vec<Found> {
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(at) = rest.find("```letibot-") {
        let after = &rest[at + 3..];
        let Some(eol) = after.find('\n') else { break };
        let name = after[..eol].trim().to_string();
        let inner = &after[eol + 1..];
        let Some(close) = inner.find("\n```") else {
            break;
        };
        let body = inner[..close].to_string();
        rest = &inner[close + 4..];
        let fallback = rest
            .strip_prefix('\n')
            .and_then(|r| r.strip_prefix(FALLBACK_START))
            .and_then(|r| r.strip_prefix('\n'))
            .and_then(|r| r.find(&format!("\n{FALLBACK_END}")).map(|end| (r, end)))
            .map(|(r, end)| {
                let text = r[..end].to_string();
                rest = &r[end + 1 + FALLBACK_END.len()..];
                text
            });
        out.push(Found {
            name,
            body,
            fallback,
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_unique_and_prefixed() {
        let mut names: Vec<_> = FENCES.iter().map(|f| f.name).collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), FENCES.len());
        assert!(names.iter().all(|n| n.starts_with("letibot-")));
    }

    #[test]
    fn every_fence_is_carried_by_a_named_route_or_push() {
        for f in FENCES {
            assert!(!f.carried_by.is_empty(), "{}", f.name);
            for r in f.carried_by {
                assert!(
                    crate::ROUTE_NAMES.contains(r) || crate::PUSHES.contains(r),
                    "{} names {r}",
                    f.name
                );
            }
        }
    }

    #[test]
    fn only_a_request_that_names_an_opt_in_fence_gets_it() {
        let named = serde_json::json!({"letibot": {"fences": [MEDIA]}});
        assert!(requested(&named, MEDIA));
        assert!(!requested(&named, TOOL));
        assert!(!requested(&serde_json::json!({"letibot": {}}), MEDIA));
        assert!(get(MEDIA).unwrap().opt_in);
    }

    #[test]
    fn scan_reads_back_what_block_and_bare_write() {
        let text = format!(
            "intro\n{}\nmiddle\n\n{}\ntail",
            block(TOOL, "{\"version\":1}", "> ran it"),
            bare(NOTICE, "{\"version\":1,\"level\":\"warn\"}"),
        );
        let found = scan(&text);
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].name, TOOL);
        assert_eq!(found[0].body, "{\"version\":1}");
        assert_eq!(found[0].fallback.as_deref(), Some("> ran it"));
        assert_eq!(found[1].name, NOTICE);
        assert_eq!(found[1].fallback, None);
    }

    #[test]
    fn a_multi_line_fallback_is_read_whole() {
        let found = scan(&block(CARD, "{}", "line one\n\n1. yes\n2. no"));
        assert_eq!(
            found[0].fallback.as_deref(),
            Some("line one\n\n1. yes\n2. no")
        );
    }

    #[test]
    fn an_unclosed_fence_is_not_a_fence() {
        assert!(scan("```letibot-tool\n{\"version\":1}").is_empty());
    }
}
