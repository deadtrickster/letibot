//! The OPERATOR's answer, read out of an artifact's data document: the back half of
//! [`TodoNeed::Decision`].
//!
//! A card ([`TodoNeed::Operator`]) is the IMMEDIATE decision - one look, one tap, in every head.
//! This is the THOROUGH one: the person studies the evidence on a page and writes an answer into
//! the artifact's own shared document. Nothing calls back into letibot: the wait sweep reads the
//! document, and the key holding a value IS the ending.
//!
//! The wait is not tied to one page's shape. `{artifact, doc, key}` says WHERE; the document says
//! WHAT COUNTS, in its own `answered_when` - a vetting page answers with `verdict`, a question page
//! with `choice`, and a page that takes a free answer with `words`. With nothing declared the
//! answer is a verdict-shaped field (`verdict`, then `choice`, then `answer`), which is what every
//! page writes today.
//!
//! A document, as the pages write it:
//!
//! ```json
//! {"schema": "ui-vetting/1",
//!  "answered_when": "verdict",
//!  "decisions": {"<key>": {"verdict": "approved", "words": "", "at": "2027-01-03T12:00:00Z"}},
//!  "order": ["<key>", "…"],
//!  "groups": {"<group id>": ["<key>", "…"]},
//!  "group": "<group id this whole page is>"}
//! ```
//!
//! The answers of a question page ride the same reader, under `answers`:
//!
//! ```json
//! {"schema": "cci-look-pages/1", "answered_when": ["choice", "words"],
//!  "answers": {"foldable": {"choice": "per page", "words": "", "at": "…"}},
//!  "order": ["order", "grouping", "links", "foldable", "theme"]}
//! ```
//!
//! The map is generic and the verdict WORDS are the page's: `ui-vetting` writes
//! `approved|rejected|changes`, `letichat-click-through-12-30` writes
//! `fix|no|keep-a|keep-b|other|leave`. Anything non-empty is a decision; nothing here branches on
//! a page's vocabulary except to put a refusal first in a line.
//!
//! Four rules the pages and this reader agree on, and nothing else spells them:
//!
//! - **Words without an answer are not an answer, unless the page says they are.** `Save words`
//!   writes a note beside a key; under the default rule only a verdict word decides it. A question
//!   page that means a free answer to decide declares `"answered_when": ["choice", "words"]`.
//! - **The newest `at` wins.** A key's answer is the newest of its own entry, its parent paths
//!   (`a/b/c` inherits `a/b` then `a`) and its group's own key (`group:<id>`). One click on a group
//!   or a change covers its screens; a later click on one screen overrides that screen. Equal
//!   stamps go to the more specific key. A key with no stamp is older than any key with one.
//! - **A group is its members**: `groups[<id>]`, or - when the document says it IS that group -
//!   its `order`, or the keys of `order` (then of `decisions`) under the group's prefix. A group
//!   nothing lists has NO members, and no members is not the same as every member decided.
//! - **Nothing read is nothing answered.** An unreachable server, a missing document, a key with
//!   no answer: the wait stands. That is the whole failure policy, and every `None` below is that.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use serde::Deserialize;

use letibot_tokencore::store::TodoNeed;

/// The document the vetting pages write, when a wait names none.
pub const DECISION_DOC: &str = "decisions";

/// The keys of a document's answer map: the vetting pages write `decisions`, a question page
/// writes `answers`, and a page that keeps no wrapper at all is read as a bare map.
const ANSWER_MAPS: [&str; 2] = ["decisions", "answers"];

/// How often a row waiting on a decision is read again. Nothing reports a verdict the way a job
/// reports its ending, so the document is the only fact and the clock has to come back to it -
/// [`super::PID_POLL`]'s sibling, with a person at the other end instead of a process.
pub const DECISION_POLL: Duration = Duration::from_secs(60);

/// How long one read may take. A document read is not a model call: a LAN GET of a few kilobytes,
/// made on the daemon's own idle pass, which one stalled server must not own.
const READ_TIMEOUT: Duration = Duration::from_secs(4);

/// How many landed verdicts one row's line names before it counts the rest.
const NAMED_ON_A_ROW: usize = 3;

/// What one key of the document holds. `words` and `at` travel with or without an answer: a note
/// saved beside an unanswered key is worth showing on the row while it waits.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Entry {
    /// The ANSWER word, as the page wrote it and from whichever field its `answered_when` names -
    /// `verdict` on a vetting page, `choice` on a question one. `None` is "nobody has answered":
    /// the field it came from is the document's business, never this reader's.
    pub verdict: Option<String>,
    pub words: String,
    /// The write's own stamp, verbatim. ISO-8601 UTC sorts as text, which is all it is used for.
    pub at: String,
}

/// Which field of an entry says the key is answered. The DOCUMENT declares it (`answered_when`), so
/// a vetting page, a question page and a page invented next month all read through this reader
/// without a change here. With nothing declared the answer is a verdict-shaped field - and a bare
/// `words` is a note, not an answer, which is the rule the vetting pages were built on.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AnsweredWhen {
    /// The fields to try, in the order the page named them. Empty with `any` false is the default.
    fields: Vec<String>,
    /// `"any"`: any non-empty field of the entry answers it, `words` included.
    any: bool,
}

impl AnsweredWhen {
    /// What a page that declares nothing means: a verdict word. `choice` is second so a question
    /// page needs no declaration either; `words` is NOT in the list - a note is not a decision.
    const DEFAULT_FIELDS: [&'static str; 3] = ["verdict", "choice", "answer"];

    /// The document's declaration: a field name, a list of them, or `"any"`.
    pub fn from_value(v: Option<&serde_json::Value>) -> AnsweredWhen {
        let mut out = AnsweredWhen::default();
        let push = |s: &str, out: &mut AnsweredWhen| {
            let s = s.trim();
            if s.eq_ignore_ascii_case("any") {
                out.any = true;
            } else if !s.is_empty() {
                out.fields.push(s.to_string());
            }
        };
        match v {
            Some(serde_json::Value::String(s)) => push(s, &mut out),
            Some(serde_json::Value::Array(list)) => {
                for f in list.iter().filter_map(|f| f.as_str()) {
                    push(f, &mut out);
                }
            }
            _ => {}
        }
        out
    }

    /// The answer one entry holds, or None when it holds none. A bare word IS the answer: a page
    /// that keeps `{"v5-timestamp": "approved"}` declares nothing and reads fine.
    fn answer_of(&self, entry: &serde_json::Value) -> Option<String> {
        let Some(obj) = entry.as_object() else {
            return entry
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
        };
        let text = |k: &str| {
            obj.get(k)
                .and_then(|x| x.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        };
        if self.fields.is_empty() && !self.any {
            return Self::DEFAULT_FIELDS.iter().find_map(|k| text(k));
        }
        if let Some(found) = self.fields.iter().find_map(|k| text(k)) {
            return Some(found);
        }
        if !self.any {
            return None;
        }
        // `any`, and the named fields held nothing: the entry's own first word, the stamp excluded
        // because a stamp without an answer is a write that decided nothing.
        obj.iter()
            .filter(|(k, _)| k.as_str() != "at")
            .filter_map(|(_, v)| v.as_str())
            .map(str::trim)
            .find(|s| !s.is_empty())
            .map(str::to_string)
    }
}

/// The verdict of one key after the inheritance rules ran.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Verdict {
    pub key: String,
    pub verdict: String,
    pub words: String,
    pub at: String,
}

impl Verdict {
    /// The line the note and the row say: `` v5-timestamp - `rejected` ("too blue") ``.
    pub fn line(&self) -> String {
        let words = flat(&self.words);
        let words = if words.is_empty() {
            String::new()
        } else {
            format!(" {words}")
        };
        format!("{} — `{}`{words}", self.key, self.verdict)
    }

    /// Whether the word reads as a refusal on the pages that exist today - `rejected` and
    /// `changes` on the vetting page, `no` and `fix` on the click-through one. Only ever used to
    /// put a refusal FIRST in a line, never to leave one out: a newer page's word is still shown.
    pub fn refused(&self) -> bool {
        matches!(
            self.verdict.as_str(),
            "rejected" | "changes" | "changes-requested" | "request-changes" | "no" | "fix"
        )
    }
}

/// What one read of one document said. `Missing` and `Unreachable` are both "not yet"; they are
/// two because the ROW says which: a document nobody has written yet is quiet, and a server that
/// will not answer is worth a line on every row waiting on it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Read {
    /// The document, with its entries and whatever it declares about groups.
    Doc(Verdicts),
    /// artifactd answered and the document is not there.
    Missing,
    /// artifactd did not answer, or answered with something that is not the document.
    Unreachable(String),
}

impl Read {
    /// The line a row shows for a read that decided nothing, empty for a document that is simply
    /// not written yet.
    pub fn complaint(&self) -> String {
        match self {
            Read::Doc(_) => String::new(),
            Read::Missing => String::new(),
            Read::Unreachable(why) => flat(why),
        }
    }
}

/// The document as read: the keys it holds, the groups it declares, the order it lists, and the
/// group it says the whole page is.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Verdicts {
    entries: BTreeMap<String, Entry>,
    groups: BTreeMap<String, Vec<String>>,
    order: Vec<String>,
    /// The document's own `group`, for a page that is one group end to end.
    page_group: Option<String>,
}

impl Verdicts {
    /// The keys the document holds an entry for.
    pub fn keys(&self) -> impl Iterator<Item = &str> {
        self.entries.keys().map(String::as_str)
    }

    pub fn entry(&self, key: &str) -> Option<&Entry> {
        self.entries.get(key)
    }

    /// The members of a group, in the order the document gives them. A group nothing lists is an
    /// empty list, which the caller reads as nobody having decided anything - never as all decided.
    pub fn members(&self, group: &str) -> Vec<String> {
        if let Some(members) = self.groups.get(group)
            && !members.is_empty()
        {
            return members.clone();
        }
        // A page that IS one group: its `order` is its membership, prefix or no prefix.
        if self.page_group.as_deref() == Some(group) {
            if !self.order.is_empty() {
                return self.order.clone();
            }
            return self.entries.keys().cloned().collect();
        }
        // Otherwise the group's id is a path prefix, and the page's own display order is what a
        // click on that heading covers.
        let under: Vec<String> = self
            .order
            .iter()
            .filter(|k| under_group(k, group))
            .cloned()
            .collect();
        if !under.is_empty() {
            return under;
        }
        self.entries
            .keys()
            .filter(|k| under_group(k, group))
            .cloned()
            .collect()
    }

    /// The chain a key inherits from, most specific first: `a/b/c`, then `a/b`, then `a`, then the
    /// group's own key.
    fn chain(key: &str, group: Option<&str>) -> Vec<String> {
        let mut chain = vec![key.to_string()];
        let mut parent = key.to_string();
        while let Some(cut) = parent.rfind('/') {
            parent.truncate(cut);
            if parent.is_empty() {
                break;
            }
            chain.push(parent.clone());
        }
        if let Some(g) = group.filter(|g| !g.is_empty()) {
            chain.push(group_key(g));
        }
        chain
    }

    /// The verdict for one key, with the inheritance the pages keep: the newest `at` among the
    /// key's own entry, its parent paths and its group's key wins, and a tie goes to the more
    /// specific key. With nothing inherited, a key whose OWN declared members are all vetted is
    /// vetted too: a change whose every screen was decided one by one.
    pub fn verdict_for(&self, key: &str, group: Option<&str>) -> Option<Verdict> {
        let mut best: Option<&Entry> = None;
        // Most specific first, so an equal stamp - which the specific key wins - is the one kept:
        // only a STRICTLY newer stamp replaces what is already held.
        for k in Self::chain(key, group) {
            let Some(entry) = self.entries.get(&k) else {
                continue;
            };
            if entry.verdict.as_deref().is_none_or(|v| v.trim().is_empty()) {
                continue;
            }
            let take = match best {
                None => true,
                Some(held) => !entry.at.is_empty() && (held.at.is_empty() || entry.at > held.at),
            };
            if take {
                best = Some(entry);
            }
        }
        if let Some(entry) = best {
            return Some(Verdict {
                key: key.to_string(),
                verdict: entry.verdict.clone().unwrap_or_default().trim().to_string(),
                words: entry.words.clone(),
                at: entry.at.clone(),
            });
        }
        // Inherited from below. Every declared member must be vetted, and the newest of them
        // supplies the word; a refusal among them is named in the words whatever the page calls it.
        let members = self.members(key);
        if members.is_empty() {
            return None;
        }
        let mut lines: Vec<Verdict> = Vec::with_capacity(members.len());
        for m in &members {
            // A member's own inheritance must not come back through the key being asked about, or
            // a key that names itself as its group would recurse for ever.
            let v = self.verdict_for(m, group.filter(|g| *g != key))?;
            lines.push(v);
        }
        let newest = lines
            .iter()
            .max_by(|a, b| a.at.cmp(&b.at))
            .cloned()
            .expect("a non-empty list has a newest");
        let refused: Vec<String> = lines
            .iter()
            .filter(|v| v.refused())
            .map(|v| format!("{}: {}", v.key, v.verdict))
            .collect();
        let mut words = newest.words;
        if !refused.is_empty() {
            words = [flat(&words), refused.join(", ")]
                .into_iter()
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join("; ");
        }
        Some(Verdict {
            key: key.to_string(),
            verdict: newest.verdict,
            words,
            at: newest.at,
        })
    }

    /// The note saved beside a key that has no verdict yet, so the row can say there is one.
    pub fn note_for(&self, key: &str, group: Option<&str>) -> Option<String> {
        Self::chain(key, group)
            .iter()
            .filter_map(|k| self.entries.get(k))
            .filter(|e| !e.words.trim().is_empty())
            .max_by(|a, b| a.at.cmp(&b.at))
            .map(|e| e.words.trim().to_string())
    }

    /// Read the document's JSON. The answers ride the `decisions` wrapper, the `answers` wrapper,
    /// or the document itself, so a page that keeps no wrapper is still readable - and a document
    /// that carries a `schema`, a `groups` key or an `order` list is not mistaken for a flat one.
    pub fn from_value(value: &serde_json::Value) -> Verdicts {
        let mut out = Verdicts::default();
        let Some(obj) = value.as_object() else {
            return out;
        };
        // The rule for what counts as an answer belongs to the document, not to the page's name.
        let when = AnsweredWhen::from_value(obj.get("answered_when"));
        let answers = |v: &serde_json::Value, is_flat: bool| -> Option<BTreeMap<String, Entry>> {
            let obj = v.as_object()?;
            Some(
                obj.iter()
                    // Every key of a wrapper is an answer. A FLAT document's are mixed with the
                    // page's own keys - its `schema`, its `order`, the group it names - and those
                    // are skipped, so a stray key is never read as somebody's answer.
                    .filter(|(k, _)| !(is_flat && RESERVED_KEYS.contains(&k.as_str())))
                    .map(|(k, e)| (k.clone(), entry_from(e, &when)))
                    .collect(),
            )
        };
        if let Some(d) = ANSWER_MAPS
            .iter()
            .find_map(|k| obj.get(*k).and_then(|v| answers(v, false)))
        {
            out.entries = d;
        } else if !SHAPED_KEYS.iter().any(|k| obj.contains_key(*k))
            && let Some(d) = answers(value, true)
        {
            out.entries = d;
        }
        if let Some(groups) = obj.get("groups").and_then(|g| g.as_object()) {
            for (g, members) in groups {
                let Some(list) = members.as_array() else {
                    continue;
                };
                out.groups.insert(
                    g.clone(),
                    list.iter()
                        .filter_map(|m| m.as_str())
                        .map(|m| m.trim().to_string())
                        .filter(|m| !m.is_empty())
                        .collect(),
                );
            }
        }
        if let Some(order) = obj.get("order").and_then(|o| o.as_array()) {
            out.order = order
                .iter()
                .filter_map(|k| k.as_str())
                .map(|k| k.trim().to_string())
                .filter(|k| !k.is_empty())
                .collect();
        }
        out.page_group = obj
            .get("group")
            .and_then(|g| g.as_str())
            .map(|g| g.trim().to_string())
            .filter(|g| !g.is_empty());
        out
    }
}

/// One entry of the document, read with the document's own rule for what counts as its answer:
/// `{choice, words, at}` under `["choice", "words"]`, `{verdict, words, at}` under nothing, or a
/// bare answer word.
fn entry_from(v: &serde_json::Value, when: &AnsweredWhen) -> Entry {
    let text = |k: &str| {
        v.get(k)
            .and_then(|x| x.as_str())
            .map(|s| s.trim().to_string())
            .unwrap_or_default()
    };
    match v {
        serde_json::Value::Object(_) => Entry {
            verdict: when.answer_of(v),
            words: text("words"),
            at: text("at"),
        },
        serde_json::Value::String(_) => Entry {
            verdict: when.answer_of(v),
            ..Entry::default()
        },
        _ => Entry::default(),
    }
}

/// The keys of a document that are the page's own and never an answer's: a flat answer map skips
/// them, a shaped document keeps them beside its map.
const RESERVED_KEYS: [&str; 6] = [
    "schema",
    "groups",
    "group",
    "order",
    "answered_when",
    "questions",
];

/// Which of those say a document is the SHAPED kind - its answers live under a wrapper, and a
/// document that carries one of them at the top level is not a flat answer map. `answered_when`
/// is deliberately NOT one: a flat map may declare its own rule and stay flat.
const SHAPED_KEYS: [&str; 3] = ["schema", "groups", "order"];

/// The address and whether a token is held, never the token itself: the rule [`Artifactd::words`]
/// keeps - a log, a notice or a row carries the address alone - holds for a debug print too.
impl std::fmt::Debug for Artifactd {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Artifactd")
            .field("base", &self.base)
            .field("token", &self.token.as_ref().map(|_| "held"))
            .field("gap", &self.gap)
            .finish()
    }
}

/// The document's own key for a group - the one a click on the group heading writes.
pub fn group_key(group: &str) -> String {
    format!("group:{group}")
}

/// Whether `key` is inside group `g`: the group itself, the group's own key, or a key under it.
fn under_group(key: &str, group: &str) -> bool {
    key == group || key == group_key(group) || key.starts_with(&format!("{group}/"))
}

/// What a wait asks for: one key, a set of them, or a group.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Want {
    Key(String),
    Keys(Vec<String>),
    Group(String),
}

impl Want {
    /// What a `decision` edge wants, with the artifact and document it belongs to. `None` for an
    /// edge that names nothing it wants - which is a broken edge, and stays a wait.
    pub fn from_need(need: &TodoNeed) -> Option<(String, String, Want)> {
        let TodoNeed::Decision {
            artifact,
            doc,
            key,
            keys,
            group,
            ..
        } = need
        else {
            return None;
        };
        let want = if !group.trim().is_empty() {
            Want::Group(group.trim().to_string())
        } else if !keys.is_empty() {
            let wanted: Vec<String> = keys
                .iter()
                .map(|k| k.trim().to_string())
                .filter(|k| !k.is_empty())
                .collect();
            if wanted.is_empty() {
                return None;
            }
            Want::Keys(wanted)
        } else if !key.trim().is_empty() {
            Want::Key(key.trim().to_string())
        } else {
            return None;
        };
        Some((
            artifact.trim().to_string(),
            if doc.trim().is_empty() {
                DECISION_DOC.to_string()
            } else {
                doc.trim().to_string()
            },
            want,
        ))
    }

    /// What the row says it waits for: `ui-vetting/v5-timestamp`, `ui-vetting/2 keys`,
    /// `ui-vetting/group:tui-md-preview`.
    pub fn label(&self, artifact: &str, doc: &str) -> String {
        let doc = if doc == DECISION_DOC {
            String::new()
        } else {
            format!(" in {doc}")
        };
        match self {
            Want::Key(k) => format!("{artifact}/{k}{doc}"),
            Want::Keys(ks) => match ks.len() {
                1 => format!("{artifact}/{}{doc}", ks[0]),
                n => format!("{artifact}/… {n} keys ({}){doc}", ks.join(", ")),
            },
            Want::Group(g) => format!("{artifact}/{}{doc}", group_key(g)),
        }
    }

    /// The group a key's inheritance should consult: the wait's own group, when it has one.
    fn group_of(&self) -> Option<&str> {
        match self {
            Want::Group(g) => Some(g.as_str()),
            _ => None,
        }
    }
}

/// What one read said about one wait.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    /// Not every key is decided. The line is what the row shows while it waits: how many are in,
    /// which of them were refused, and any note saved beside one that is still waiting.
    Pending(String),
    /// Every key the wait wants holds a verdict, oldest decision first.
    Decided(Vec<Verdict>),
}

/// Read one wait out of one document. A wait that names nothing it wants is `Pending`: a broken
/// edge is not a decided one, and nothing here clears a row on a read nobody asked for.
pub fn status(want: &Want, verdicts: &Verdicts) -> Status {
    let members = match want {
        Want::Key(k) => vec![k.clone()],
        Want::Keys(ks) => ks.clone(),
        Want::Group(g) => verdicts.members(g),
    };
    let group = want.group_of();
    if members.is_empty() {
        return Status::Pending(match want {
            Want::Group(g) => format!("{} lists no members yet", group_key(g)),
            _ => "the wait names no key".to_string(),
        });
    }
    let mut decided: Vec<Verdict> = Vec::new();
    let mut missing: Vec<String> = Vec::new();
    for key in &members {
        match verdicts.verdict_for(key, group) {
            Some(v) => decided.push(v),
            None => missing.push(key.clone()),
        }
    }
    if missing.is_empty() {
        // Oldest decision first: the note reads as the sequence of clicks.
        decided.sort_by(|a, b| a.at.cmp(&b.at).then(a.key.cmp(&b.key)));
        return Status::Decided(decided);
    }
    // Every landed verdict is named here, refusal first: a `rejected` is not held back until the
    // last approval arrives.
    decided.sort_by(|a, b| b.refused().cmp(&a.refused()).then(a.key.cmp(&b.key)));
    let named: Vec<String> = decided
        .iter()
        .take(NAMED_ON_A_ROW)
        .map(Verdict::line)
        .collect();
    let more = decided.len() - named.len();
    let mut line = if decided.is_empty() {
        format!("0 of {} decided", members.len())
    } else {
        format!(
            "{} of {} decided{}: {} — {}/{} still waiting",
            decided.len(),
            members.len(),
            if more == 0 {
                String::new()
            } else {
                format!(" (+{more} more)")
            },
            named.join("; "),
            missing.len(),
            members.len()
        )
    };
    // A note saved beside a key still waiting is worth reading now, not after the verdict.
    if let Some(note) = missing
        .iter()
        .filter_map(|k| verdicts.note_for(k, group))
        .next()
    {
        line.push_str(&format!("; note saved: {}", flat(&note)));
    }
    Status::Pending(flat(&line))
}

/// Whether two edges wait on the SAME decision: the same artifact, the same document and the same
/// keys. `progress` is the sweep's line written into the edge, not part of the wait, so a row
/// restated without it still holds the wait it had - and a re-attach of a wait the row already
/// carries is no change at all.
pub fn same_wait(a: &TodoNeed, b: &TodoNeed) -> bool {
    match (Want::from_need(a), Want::from_need(b)) {
        (Some((aa, ad, aw)), Some((ba, bd, bw))) => aa == ba && ad == bd && aw == bw,
        // An edge that names nothing it wants matches no wait, not even another broken one: the
        // row keeps one wait per row and the second one replaces it.
        _ => false,
    }
}

/// What a row waiting on `want` shows while it waits, from one read of the document: `None` when
/// that read DECIDED it, the line otherwise. The line is the state of the vetting, never a verdict.
pub fn pending_line(read: &Read, want: &Want) -> Option<String> {
    match read {
        Read::Doc(verdicts) => match status(want, verdicts) {
            Status::Decided(_) => None,
            Status::Pending(line) => Some(line),
        },
        // artifactd answered and there is no document yet: the page has not been written, which is
        // a fact the row may say, and nothing more.
        Read::Missing => Some("the page holds no decisions yet".to_string()),
        Read::Unreachable(why) => Some(why.clone()),
    }
}

/// The note a row gets when its decision wait clears: every verdict the wait wanted, oldest first,
/// so the note reads as the sequence of clicks and the words the person wrote are kept.
pub fn decided_note(verdicts: &[Verdict]) -> String {
    let named: Vec<String> = verdicts
        .iter()
        .take(NAMED_ON_A_ROW)
        .map(Verdict::line)
        .collect();
    let more = verdicts.len().saturating_sub(named.len());
    let tail = if more == 0 {
        String::new()
    } else {
        format!(" (+{more} more)")
    };
    format!("{}{tail}", named.join("; "))
}

/// Where to read the document from, and the token to read it with. The token is never in anything
/// this type says: [`Artifactd::words`] is all a log, a notice or a row may carry.
#[derive(Clone)]
pub struct Artifactd {
    /// `http://HOST:PORT[/prefix]` - artifactd's own base, mount path included.
    base: String,
    token: Option<String>,
    /// How long one read may answer for this reader: the sweep runs at every turn end, and a page
    /// a person decides on once an hour does not need one read per turn.
    gap: Duration,
    /// SHARED between the clones of a reader, so one process reads one document once per `gap`: the
    /// sweep runs for every open session on every idle pass, and a vetting page is one document,
    /// not one per session and per pass.
    reads: std::sync::Arc<std::sync::Mutex<BTreeMap<String, (Read, Instant)>>>,
}

impl Artifactd {
    /// The box's reader, ONE per process. Without it, every open session's sweep would read this
    /// box's config file on every idle pass; instead the address - and the sentence for a box that
    /// has none - is settled once per [`DECISION_POLL`]. `Err` is a wait that stands, never a
    /// failure: a server that is not there is not a verdict.
    pub fn shared() -> Result<Artifactd, String> {
        let none = || Err("this box has no artifactd address to read a decision from".to_string());
        let mut held = SHARED.lock().unwrap_or_else(|e| e.into_inner());
        if held
            .as_ref()
            .is_none_or(|(at, _)| at.elapsed() >= DECISION_POLL)
        {
            *held = Some((Instant::now(), Artifactd::from_box()));
        }
        held.as_ref()
            .map(|(_, said)| said.clone())
            .unwrap_or_else(none)
    }

    /// The process's reader, replaced wholesale, and held for a full [`DECISION_POLL`] so the
    /// sweep that follows reads through it. Production never calls this: it is the seam a test
    /// aims the sweep at its own fake artifactd, which is the only way a test of a wait can be a
    /// test of a read without a server.
    pub fn set_shared(ad: Result<Artifactd, String>) {
        *SHARED.lock().unwrap_or_else(|e| e.into_inner()) = Some((Instant::now(), ad));
    }
}

/// What [`Artifactd::shared`] holds: the reader this process reads through, and when it was
/// settled. The `Err` of a box with no address is held for the same window, so a missing server
/// is one config read per window and not one per row per pass.
static SHARED: std::sync::Mutex<Option<(Instant, Result<Artifactd, String>)>> =
    std::sync::Mutex::new(None);

/// Whether a call to [`Artifactd::doc`] went out or was answered from the last one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cache {
    Fresh,
    Read,
}

impl Artifactd {
    /// The server as the box spells it, or why there is none. A wait whose server cannot be named
    /// stays pending and says this on its row.
    pub fn from_box() -> Result<Artifactd, String> {
        Artifactd::from_lookup(|k| std::env::var(k).ok())
    }

    pub(crate) fn from_lookup(env: impl Fn(&str) -> Option<String>) -> Result<Artifactd, String> {
        let cfg = artifactd_config(&env);
        let base = ["LETIBOT_ARTIFACTD_URL", "ARTIFACTD_SERVER", "ARTIFACTD_URL"]
            .iter()
            .find_map(|k| env(k).filter(|v| !v.trim().is_empty()))
            .or_else(|| {
                cfg.as_ref()
                    .and_then(|c| c.public_url.clone())
                    .map(|v| v.trim().to_string())
                    .filter(|v| !v.is_empty())
            })
            .or_else(|| {
                cfg.as_ref()
                    .and_then(|c| c.addr.as_deref())
                    .map(|addr| format!("http://127.0.0.1{}", port_of(addr)))
            })
            .ok_or_else(|| {
                "no artifactd server is configured - set `public_url` in \
                 ~/.config/artifactd/config.json, or LETIBOT_ARTIFACTD_URL"
                    .to_string()
            })?;
        let base = base.trim().trim_end_matches('/').to_string();
        if base.starts_with("https://") {
            // The tree's one blocking client speaks plain HTTP. The same documents are readable on
            // artifactd's own LAN address, which is what a decision wait is pointed at.
            return Err(format!(
                "`{base}` is https and this read is plain HTTP: point LETIBOT_ARTIFACTD_URL at \
                 the LAN address (http://HOST:8788[/prefix])"
            ));
        }
        let token = ["LETIBOT_ARTIFACTD_TOKEN", "ARTIFACTD_TOKEN"]
            .iter()
            .find_map(|k| env(k).filter(|v| !v.trim().is_empty()))
            .or_else(|| {
                cfg.as_ref()
                    .and_then(|c| c.read_token.clone())
                    .filter(|v| !v.trim().is_empty())
            })
            .or_else(|| {
                cfg.as_ref()
                    .and_then(|c| c.token.clone())
                    .filter(|v| !v.trim().is_empty())
            });
        Ok(Artifactd {
            base,
            token,
            gap: DECISION_POLL,
            reads: Default::default(),
        })
    }

    /// A reader aimed at one URL with no cache: a test's fake artifactd, where every read must be
    /// the read the test just made.
    pub fn for_test(base: &str) -> Artifactd {
        Artifactd {
            base: base.trim_end_matches('/').to_string(),
            token: None,
            gap: Duration::ZERO,
            reads: Default::default(),
        }
    }

    /// The server's address in the words a person, a log or a row may read. No token, ever.
    pub fn words(&self) -> String {
        self.base.clone()
    }

    /// One document, read at most once per `gap`. The key is artifact and document together: two
    /// waits on one document are one read.
    pub fn doc(&self, artifact: &str, doc: &str) -> (Read, Cache) {
        let key = format!("{artifact}/{doc}");
        if self.gap > Duration::ZERO
            && let Some((read, at)) = self
                .reads
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(&key)
            && at.elapsed() < self.gap
        {
            return (read.clone(), Cache::Fresh);
        }
        let read = self.read(artifact, doc);
        if self.gap > Duration::ZERO {
            self.reads
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(key, (read.clone(), Instant::now()));
        }
        (read, Cache::Read)
    }

    fn read(&self, artifact: &str, doc: &str) -> Read {
        let Some((host, port, prefix)) = split_base(&self.base) else {
            return Read::Unreachable(format!(
                "`{}` is not an http://HOST:PORT[/prefix] address",
                self.base
            ));
        };
        let mut endpoint = letibot_http::Endpoint::new(host, port);
        endpoint.read_timeout = READ_TIMEOUT;
        endpoint.connect_timeout = READ_TIMEOUT;
        let path = format!(
            "{prefix}/api/artifact/{}/data/{}",
            encode(artifact),
            encode(doc)
        );
        let token = self.token.clone().unwrap_or_default();
        let auth = format!("Bearer {token}");
        let headers: Vec<(&str, &str)> = if token.is_empty() {
            vec![("Accept", "application/json")]
        } else {
            vec![
                ("Accept", "application/json"),
                ("Authorization", auth.as_str()),
            ]
        };
        let req = letibot_http::Request::get(&path).with_headers(&headers);
        match letibot_http::send(&endpoint, req).and_then(|b| b.read_to_string()) {
            Ok(body) => match serde_json::from_str::<DocView>(&body) {
                Ok(view) => match view.value {
                    Some(value) => Read::Doc(Verdicts::from_value(&value)),
                    None => Read::Missing,
                },
                // Not JSON, or not the document's envelope: an HTML error page, a proxy's body.
                Err(e) => Read::Unreachable(format!(
                    "the read of {artifact}/{doc} is not a document: {e}"
                )),
            },
            Err(letibot_http::HttpError::Status { code: 404, .. }) => Read::Missing,
            Err(letibot_http::HttpError::Status { code, body, .. }) => Read::Unreachable(format!(
                "artifactd answered {code} for {artifact}/{doc}: {}",
                flat(body.lines().next().unwrap_or_default())
            )),
            Err(e) => Read::Unreachable(format!("artifactd at {} did not answer: {e}", self.base)),
        }
    }
}

/// What `GET /api/artifact/{id}/data/{doc}` answers. Only the value is read: `rev` and the writer
/// are the page's business, and a verdict is a verdict whoever wrote it.
#[derive(Debug, Deserialize)]
struct DocView {
    #[serde(default)]
    value: Option<serde_json::Value>,
}

/// The box's artifactd config, if it has one. Only what this read needs is kept, and no value
/// read from it is ever said by this crate.
#[derive(Debug, Deserialize, Default)]
struct ArtifactdCfg {
    #[serde(default)]
    public_url: Option<String>,
    #[serde(default)]
    addr: Option<String>,
    #[serde(default)]
    read_token: Option<String>,
    #[serde(default)]
    token: Option<String>,
}

fn artifactd_config(env: &impl Fn(&str) -> Option<String>) -> Option<ArtifactdCfg> {
    let path = env("ARTIFACTD_CONFIG")
        .map(std::path::PathBuf::from)
        .or_else(|| {
            let dir = env("XDG_CONFIG_HOME")
                .map(std::path::PathBuf::from)
                .or_else(|| env("HOME").map(|h| std::path::PathBuf::from(h).join(".config")))?;
            Some(dir.join("artifactd").join("config.json"))
        })?;
    serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()
}

/// `:8788` / `127.0.0.1:8788` / `8788` -> `:8788`, the way artifactd's own `LocalURL` spells it.
fn port_of(addr: &str) -> String {
    let addr = addr.trim();
    let tail = addr.rsplit(':').next().unwrap_or_default();
    if !tail.is_empty() && tail.chars().all(|c| c.is_ascii_digit()) {
        format!(":{tail}")
    } else {
        ":8788".to_string()
    }
}

/// `http://HOST:PORT[/prefix]` into its parts, `None` for anything else. A bare `HOST:PORT` is
/// taken as http, which is what artifactd serves on the LAN; any other scheme is refused rather
/// than read as a host, because the tree's one blocking client speaks plain HTTP only.
pub(crate) fn split_base(base: &str) -> Option<(String, u16, String)> {
    let rest = match base.find("://") {
        Some(_) => base.strip_prefix("http://")?,
        None => base,
    };
    let (authority, prefix) = match rest.find('/') {
        Some(at) => (&rest[..at], rest[at..].trim_end_matches('/').to_string()),
        None => (rest, String::new()),
    };
    if authority.is_empty() {
        return None;
    }
    let (host, port) = match authority.rsplit_once(':') {
        Some((h, p)) => (h.to_string(), p.parse::<u16>().ok()?),
        None => (authority.to_string(), 80),
    };
    if host.is_empty() {
        return None;
    }
    Some((host, port, prefix))
}

/// Percent-encode one path segment. Only what a URL cannot carry is escaped, so a slug stays a
/// slug in the request line a person can read back.
fn encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// One line, capped: what a document's words become on a row or in a note.
fn flat(s: &str) -> String {
    let one = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if one.chars().count() <= 160 {
        return one;
    }
    let cut = one
        .char_indices()
        .nth(159)
        .map(|(at, _)| at)
        .unwrap_or(one.len());
    format!("{}…", &one[..cut])
}
