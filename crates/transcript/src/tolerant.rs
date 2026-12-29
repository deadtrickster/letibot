//! Every enum a stored transcript row carries, read tolerantly.
//!
//! A stored row outlives the build that wrote it the moment the box is rolled back, and a closed
//! enum is a claim about the future: with no catch-all, one word this build has never seen fails
//! the WHOLE transcript load, so a new release's kind makes every session that used it unopenable
//! by the old one. So a row's enum words are read here. An unknown word becomes the plainest
//! value of that enum and the row keeps its own words: the model still reads the text, a head
//! draws one plain line, and where the fallback can carry the word it does.
//!
//! What still fails is a value with no word to name at all — a field that is a number, a row that
//! is not an object, a tagged object whose tag is missing. A row that fails for a reason this build
//! cannot name — its own kind word is there, some field of it is not — is kept the same way, since
//! the choice is between one row drawn plain and a whole session that will not open, and the row as
//! stored rides in `facts` so a corrupt row stays inspectable instead of silently plain.
//!
//! `NoticeKind` already carries its own catch-all (`#[serde(other)]` on `Unknown`), which covers a
//! bare word. These readers cover both spellings a newer build can write: the bare word, and the
//! variant that arrives with fields of its own, which `#[serde(other)]` cannot read. Each fallback
//! below says why that value is the plain one.

use serde::Deserialize;
use serde::de::{DeserializeOwned, Deserializer, Error as _};
use serde_json::Value;

use crate::blob::{AltBy, BlobState};
use crate::{
    Backgrounding, CallOrigin, NoticeKind, OfferKind, ReasoningField, SegmentEdge, Speaker,
    SystemOrigin, ToolOutcome, TranscriptItem, UserPart,
};

/// The words a row of any kind carries, in the order the kinds carry them: a `Notice` and a
/// `System` say `text`, a tool result says `payload`, an offer says `title`, a segment says
/// `label`. A row with no words of its own keeps its kind word, so the reader at least knows
/// something was there.
const ROW_WORD_KEYS: [&str; 6] = ["text", "payload", "title", "body", "label", "alt"];

/// A stored row's JSON, read by a build that may not have a variant for the `type` it names.
///
/// A row this build cannot read becomes the plainest row there is: a [`TranscriptItem::Notice`]
/// of [`NoticeKind::Unknown`] whose `text` is the row's own words — so the model still gets them
/// and every head draws one plain line — and whose `facts` are the row exactly as stored, so the
/// kind the newer build wrote is still on the row and nothing is thrown away.
///
/// A value with no `type` word at all stays the error it was: that is corruption, not a rollback.
pub fn row_from_json(raw: &str) -> Result<TranscriptItem, serde_json::Error> {
    match serde_json::from_str::<TranscriptItem>(raw) {
        Ok(item) => Ok(item),
        Err(err) => match plain_row(raw) {
            Some(plain) => Ok(plain),
            None => Err(err),
        },
    }
}

/// The row to keep in place of one that cannot be read, or `None` when there is not even a kind
/// word to keep.
fn plain_row(raw: &str) -> Option<TranscriptItem> {
    let row: Value = serde_json::from_str(raw).ok()?;
    let word = row.get("type").and_then(Value::as_str)?;
    let text = ROW_WORD_KEYS
        .iter()
        .filter_map(|key| row.get(*key).and_then(Value::as_str))
        .find(|s| !s.trim().is_empty())
        .map_or_else(|| format!("[{word}]"), str::to_string);
    Some(TranscriptItem::Notice {
        kind: NoticeKind::Unknown,
        text,
        facts: Some(row),
    })
}

/// Read `T` with this build's own reader, and read `plain(word)` when the value names a `word`
/// this build has no variant for. `tag` is the field an internally tagged enum spells its kind in
/// (`"outcome"`), and `None` for one spelled by a bare word or by the single key of an object.
///
/// The value is buffered so the word can be named after the strict reader refused it, and so a
/// variant that arrives with fields of its own is still just a word to fall back on.
fn word_or_plain<'de, D, T>(
    d: D,
    tag: Option<&str>,
    plain: impl FnOnce(&str) -> T,
) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: DeserializeOwned,
{
    let raw = Value::deserialize(d)?;
    if let Ok(known) = T::deserialize(&raw) {
        return Ok(known);
    }
    match word_of(&raw, tag) {
        Some(word) => Ok(plain(word)),
        None => Err(D::Error::custom(format!(
            "a stored row holds {} where this build reads a tagged value, with no word to fall back on",
            crate::text::clip_chars(&raw.to_string(), 120)
        ))),
    }
}

/// The word `v` is tagged with: a bare string, the value of the tag field of an internally tagged
/// object, or the single key of an externally tagged one. `None` when it carries no word.
fn word_of<'a>(v: &'a Value, tag: Option<&str>) -> Option<&'a str> {
    match v {
        Value::String(word) => Some(word),
        Value::Object(fields) => match tag {
            Some(key) => fields.get(key).and_then(Value::as_str),
            None if fields.len() == 1 => fields.keys().next().map(String::as_str),
            None => None,
        },
        _ => None,
    }
}

/// Who said a `User` row. A word this build has no variant for says nothing about who wrote it,
/// which is exactly what `Agent` already means: the row is not the operator's words, and nothing
/// built on it is an authorisation.
pub(crate) fn speaker<'de, D>(d: D) -> Result<Speaker, D::Error>
where
    D: Deserializer<'de>,
{
    word_or_plain(d, None, |_| Speaker::Agent)
}

/// Which system row this is. `Update`, because the one thing an unknown origin cannot be is the
/// prompt the session opened with: a row this build has no word for is a later change, and a
/// later change is what the model has not seen yet.
pub(crate) fn system_origin<'de, D>(d: D) -> Result<SystemOrigin, D::Error>
where
    D: Deserializer<'de>,
{
    word_or_plain(d, None, |_| SystemOrigin::Update)
}

/// Which wire field a thought is replayed into. `Inline`, the same reading the door's own reader
/// gives an unknown field word (`opencode::v2`): the thought keeps its text and loses only the
/// field it was replayed into, which costs a prefix cache and never a word.
pub(crate) fn reasoning_field<'de, D>(d: D) -> Result<ReasoningField, D::Error>
where
    D: Deserializer<'de>,
{
    word_or_plain(d, None, |_| ReasoningField::Inline)
}

/// How a call ended. A word this build has no variant for is neither `Ok` nor any of the ways a
/// call stops, and the honest reading is the one that claims no success: the payload is a sibling
/// field, so the result text the newer build stored rides on regardless.
pub(crate) fn tool_outcome<'de, D>(d: D) -> Result<ToolOutcome, D::Error>
where
    D: Deserializer<'de>,
{
    word_or_plain(d, Some("outcome"), |word| ToolOutcome::Failed {
        reason: format!("unknown outcome `{word}` written by a newer build"),
    })
}

/// How a command came to be in the background. `Promoted`: the runtime moved it, which is the one
/// claim that attributes the move to nobody but the runtime and tells the model it did not ask.
pub(crate) fn backgrounding<'de, D>(d: D) -> Result<Backgrounding, D::Error>
where
    D: Deserializer<'de>,
{
    word_or_plain(d, Some("how"), |_| Backgrounding::Promoted)
}

/// Who asked for a call. [`CallOrigin::Unknown`] is the plain reading and the safe one: every
/// reader of this field asks whether it was the OPERATOR, and an unknown word is not.
pub(crate) fn call_origin<'de, D>(d: D) -> Result<Option<CallOrigin>, D::Error>
where
    D: Deserializer<'de>,
{
    word_or_plain(d, None, |_| Some(CallOrigin::Unknown))
}

/// What an offer offered. [`OfferKind::Unknown`] draws the line without a lead word rather than
/// under somebody else's; the title and body are sibling fields and ride on.
pub(crate) fn offer_kind<'de, D>(d: D) -> Result<OfferKind, D::Error>
where
    D: Deserializer<'de>,
{
    word_or_plain(d, None, |_| OfferKind::Unknown)
}

/// Which end of a segment a mark is. `Close`, because an unknown word must not open a segment
/// that never ends: closing one that was never open costs a delimiter and nothing else.
pub(crate) fn segment_edge<'de, D>(d: D) -> Result<SegmentEdge, D::Error>
where
    D: Deserializer<'de>,
{
    word_or_plain(d, None, |_| SegmentEdge::Close)
}

/// The parts of a person's message. A part whose kind this build has no variant for keeps its own
/// words as a text part; a part with no words of its own says which kind it was, so the reader
/// knows something stood there. The other parts of the row are read strictly and ride on.
pub(crate) fn user_parts<'de, D>(d: D) -> Result<Vec<UserPart>, D::Error>
where
    D: Deserializer<'de>,
{
    Vec::<Value>::deserialize(d)?
        .into_iter()
        .map(|part| match UserPart::deserialize(&part) {
            Ok(known) => Ok(known),
            Err(_) => match word_of(&part, Some("kind")) {
                Some(word) => Ok(UserPart::Text {
                    text: part
                        .get("text")
                        .and_then(Value::as_str)
                        .filter(|t| !t.is_empty())
                        .map_or_else(|| format!("[{word}]"), str::to_string),
                }),
                None => Err(D::Error::custom(format!(
                    "a stored row holds {} where this build reads a message part, and no kind \
                     word to fall back on",
                    crate::text::clip_chars(&part.to_string(), 120)
                ))),
            },
        })
        .collect()
}

/// Where a blob's bytes are. `Gone`: the one state that never claims bytes this build cannot name
/// are here, so a request falls back to the row's alt text instead of reading nothing.
pub(crate) fn blob_state<'de, D>(d: D) -> Result<Option<BlobState>, D::Error>
where
    D: Deserializer<'de>,
{
    word_or_plain(d, None, |_| Some(BlobState::Gone))
}

/// Who wrote a blob's alt. `Summary`: the harness's own words, which is the claim that puts the
/// least authority on a caption this build cannot attribute.
pub(crate) fn alt_by<'de, D>(d: D) -> Result<Option<AltBy>, D::Error>
where
    D: Deserializer<'de>,
{
    word_or_plain(d, None, |_| Some(AltBy::Summary))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ToolCall, blob::BlobRef};
    use serde_json::json;

    /// The row a newer build writes and this one opens: JSON straight from a build with a variant
    /// this one does not have.
    fn row(json: &str) -> TranscriptItem {
        serde_json::from_str(json).expect("a word this build has never seen still decodes")
    }

    /// A `User` row whose speaker word is newer than this build, in both spellings a newer variant
    /// takes on the wire: the bare word, and the word with fields of its own.
    #[test]
    fn an_unknown_speaker_is_nobody_at_all() {
        for newer in [
            r#"{"type":"user","parts":[{"kind":"text","text":"a word"}],"speaker":"child"}"#,
            r#"{"type":"user","parts":[{"kind":"text","text":"a word"}],"speaker":{"child":{"from":"c-1"}}}"#,
        ] {
            let item = row(newer);
            assert_eq!(
                item,
                TranscriptItem::User {
                    parts: vec![UserPart::Text {
                        text: "a word".into()
                    }],
                    speaker: Speaker::Agent,
                },
                "{newer}"
            );
            let TranscriptItem::User { speaker, .. } = &item else {
                unreachable!("the row keeps its kind");
            };
            assert!(
                !speaker.is_operator(),
                "a row whose speaker this build cannot name is nobody's authority: {newer}"
            );
        }
    }

    /// A `System` row from a build with a new origin is a later change, not the opening prompt.
    #[test]
    fn an_unknown_system_origin_is_a_later_change() {
        for newer in [
            r#"{"type":"system","text":"the box moved","origin":"rolled_forward"}"#,
            r#"{"type":"system","text":"the box moved","origin":{"rolled_forward":{"at":7}}}"#,
        ] {
            assert_eq!(
                row(newer),
                TranscriptItem::System {
                    text: "the box moved".into(),
                    origin: SystemOrigin::Update,
                },
                "{newer}"
            );
        }
    }

    /// A thought whose wire field this build has no name for keeps its text and rides inline.
    #[test]
    fn an_unknown_reasoning_field_rides_inline() {
        for newer in [
            r#"{"type":"reasoning","text":"a thought","field":"sealed_inline"}"#,
            r#"{"type":"reasoning","text":"a thought","field":{"sealed_inline":{"sig":"x"}}}"#,
        ] {
            assert_eq!(
                row(newer),
                TranscriptItem::Reasoning {
                    text: "a thought".into(),
                    field: ReasoningField::Inline,
                    truncated: false,
                },
                "{newer}"
            );
        }
    }

    /// A call whose ending this build cannot name claims no success, and keeps the result text.
    #[test]
    fn an_unknown_tool_outcome_claims_no_success() {
        let item = row(r#"{"type":"tool_result","call_id":"c1","name":"bash",
                "outcome":{"outcome":"aborted","code":7},"payload":"the output"}"#);
        assert_eq!(
            item,
            TranscriptItem::ToolResult {
                call_id: "c1".into(),
                name: "bash".into(),
                outcome: ToolOutcome::Failed {
                    reason: "unknown outcome `aborted` written by a newer build".into(),
                },
                payload: "the output".into(),
                edits: vec![],
                origin: None,
                media: None,
                blobs: vec![],
                ran_ms: None,
                decision: None,
            }
        );
        assert!(
            item.reaches_model(),
            "the result text still reaches the model"
        );
    }

    /// A backgrounding this build has no word for is the runtime's doing, nobody's.
    #[test]
    fn an_unknown_backgrounding_is_the_runtime_promoting_it() {
        let item = row(
            r#"{"type":"tool_result","call_id":"c1","name":"bash","outcome":
                {"outcome":"backgrounded","handle":"j1","ran_for_ms":5,
                 "how":{"how":"dragged","by":"dead"},"next":"job_output"},
                "payload":""}"#,
        );
        let TranscriptItem::ToolResult { outcome, .. } = &item else {
            panic!("the row keeps its kind: {item:?}");
        };
        assert_eq!(
            outcome,
            &ToolOutcome::Backgrounded {
                handle: "j1".into(),
                ran_for_ms: 5,
                how: Backgrounding::Promoted,
                next: "job_output".into(),
            }
        );
    }

    /// An origin this build has no word for is not the operator's act.
    #[test]
    fn an_unknown_call_origin_is_not_an_operators_act() {
        for newer in [
            r#"{"type":"tool_result","call_id":"c1","name":"bash","outcome":"ok","payload":"","origin":"machine"}"#,
            r#"{"type":"tool_result","call_id":"c1","name":"bash","outcome":"ok","payload":"","origin":{"machine":{"id":"m-1"}}}"#,
        ] {
            let item = row(newer);
            let TranscriptItem::ToolResult { origin, .. } = &item else {
                panic!("the row keeps its kind: {item:?}");
            };
            assert_eq!(origin, &Some(CallOrigin::Unknown), "{newer}");
        }
    }

    /// An offer of a kind this build has no word for keeps its headline and its body.
    #[test]
    fn an_unknown_offer_kind_keeps_its_headline() {
        for newer in [
            r#"{"type":"offer","kind":"commit","title":"a commit","body":"1 file changed"}"#,
            r#"{"type":"offer","kind":{"commit":{"sha":"abc"}},"title":"a commit","body":"1 file changed"}"#,
        ] {
            assert_eq!(
                row(newer),
                TranscriptItem::Offer {
                    kind: OfferKind::Unknown,
                    title: "a commit".into(),
                    body: "1 file changed".into(),
                },
                "{newer}"
            );
        }
    }

    /// An edge word this build has no variant for closes the segment rather than opening one that
    /// never ends.
    #[test]
    fn an_unknown_segment_edge_closes_the_segment() {
        for newer in [
            r#"{"type":"segment_mark","segment_id":"s1","label":"turn 3","kind":"turn","edge":"boundary"}"#,
            r#"{"type":"segment_mark","segment_id":"s1","label":"turn 3","kind":"turn","edge":{"boundary":{"at":9}}}"#,
        ] {
            let item = row(newer);
            let TranscriptItem::SegmentMark { edge, label, .. } = &item else {
                panic!("the row keeps its kind: {item:?}");
            };
            assert_eq!(edge, &SegmentEdge::Close, "{newer}");
            assert_eq!(label, "turn 3");
        }
    }

    /// A part of a message this build cannot read keeps its own words, and says which kind it was
    /// when it has none. The parts around it are read as written.
    #[test]
    fn an_unknown_message_part_keeps_its_words() {
        let item = row(r#"{"type":"user","speaker":"operator","parts":[
                 {"kind":"text","text":"look at this"},
                 {"kind":"hologram","frames":["a","b"]},
                 {"kind":"text","text":"and this"}]}"#);
        assert_eq!(
            item,
            TranscriptItem::User {
                parts: vec![
                    UserPart::Text {
                        text: "look at this".into()
                    },
                    UserPart::Text {
                        text: "[hologram]".into()
                    },
                    UserPart::Text {
                        text: "and this".into()
                    },
                ],
                speaker: Speaker::Operator,
            }
        );
        assert!(item.reaches_model(), "the message still reaches the model");
    }

    /// A part with words of its own keeps them instead of the marker.
    #[test]
    fn an_unknown_message_part_with_text_keeps_that_text() {
        let item = row(
            r#"{"type":"user","parts":[{"kind":"hologram","text":"the caption"}],"speaker":"agent"}"#,
        );
        assert_eq!(
            item,
            TranscriptItem::User {
                parts: vec![UserPart::Text {
                    text: "the caption".into()
                }],
                speaker: Speaker::Agent,
            }
        );
    }

    /// A blob in a state this build has no word for does not claim its bytes are here, and a
    /// caption this build cannot attribute does not claim the producer wrote it.
    #[test]
    fn an_unknown_blob_state_and_alt_author_are_the_plain_ones() {
        let item = row(
            r#"{"type":"tool_result","call_id":"c1","name":"read","outcome":"ok","payload":"",
                 "blobs":[{"id":"ab","kind":"image","mime":"image/png","bytes":2,
                           "state":"archived_to_deneb","alt_by":"poster","alt":"a chart"}]}"#,
        );
        let TranscriptItem::ToolResult { blobs, .. } = item else {
            panic!("a tool_result row keeps its kind");
        };
        assert_eq!(
            blobs,
            vec![BlobRef {
                id: "ab".into(),
                kind: "image".into(),
                mime: "image/png".into(),
                bytes: 2,
                name: None,
                width: None,
                height: None,
                duration_ms: None,
                poster: None,
                state: Some(BlobState::Gone),
                origin: None,
                alt: "a chart".into(),
                alt_by: Some(AltBy::Summary),
            }]
        );
    }

    /// A row of a kind this build has no variant for is the plain row that keeps its text, and
    /// the row as stored rides in `facts` so the newer build's word is not lost.
    #[test]
    fn an_unknown_row_type_is_a_plain_row_that_keeps_its_text() {
        let item = row_from_json(
            r#"{"type":"plan_update","plan_id":"p-3","text":"ship the tolerant rows"}"#,
        )
        .expect("a row of a kind this build has never seen still loads");
        assert_eq!(
            item,
            TranscriptItem::Notice {
                kind: NoticeKind::Unknown,
                text: "ship the tolerant rows".into(),
                facts: Some(
                    json!({"type": "plan_update", "plan_id": "p-3", "text": "ship the tolerant rows"})
                ),
            }
        );
        assert!(item.reaches_model(), "the model still gets the row's words");
    }

    /// A wordless row of an unknown kind says which kind it was, and keeps the row.
    #[test]
    fn an_unknown_row_type_with_no_words_names_itself() {
        let item = row_from_json(r#"{"type":"plan_update","plan_id":"p-3"}"#).unwrap();
        let TranscriptItem::Notice { kind, text, facts } = &item else {
            panic!("a plain row: {item:?}");
        };
        assert_eq!(*kind, NoticeKind::Unknown);
        assert_eq!(text, "[plan_update]");
        assert_eq!(facts.as_ref().unwrap()["plan_id"], "p-3");
    }

    /// What is NOT a new word stays an error: a value with no word to fall back on is corruption,
    /// and a store full of plain rows is exactly what a silent corruption would look like.
    #[test]
    fn a_value_with_no_word_at_all_is_still_an_error() {
        assert!(
            serde_json::from_str::<TranscriptItem>(
                r#"{"type":"tool_result","call_id":"c1","name":"bash","outcome":7,"payload":""}"#
            )
            .is_err(),
            "an outcome that is not a tagged value is not a newer kind"
        );
        assert!(
            serde_json::from_str::<TranscriptItem>(
                r#"{"type":"user","parts":[{"text":"no kind word"}],"speaker":"agent"}"#
            )
            .is_err(),
            "a part with no kind word is not a newer kind"
        );
        assert!(
            row_from_json(r#"{"text":"a row with no type"}"#).is_err(),
            "a row with no type word is not a newer kind"
        );
        assert!(
            row_from_json("not json at all").is_err(),
            "nor is a torn row"
        );
    }

    /// Every fallback is a value this build can write back: a row read tolerantly re-encodes and
    /// reads back as itself, so a session opened on a rollback does not corrupt the store when it
    /// rewrites the row.
    #[test]
    fn every_fallback_re_encodes_as_itself() {
        let rows = [
            r#"{"type":"user","parts":[{"kind":"text","text":"a"}],"speaker":"child"}"#,
            r#"{"type":"system","text":"s","origin":"rolled_forward"}"#,
            r#"{"type":"reasoning","text":"r","field":"sealed_inline"}"#,
            r#"{"type":"tool_result","call_id":"c","name":"n","outcome":{"outcome":"aborted"},"payload":"p"}"#,
            r#"{"type":"tool_result","call_id":"c","name":"n","outcome":"ok","payload":"","origin":"machine"}"#,
            r#"{"type":"offer","kind":"commit","title":"t","body":"b"}"#,
            r#"{"type":"segment_mark","segment_id":"s","label":"l","kind":"turn","edge":"boundary"}"#,
            r#"{"type":"tool_result","call_id":"c","name":"n","outcome":"ok","payload":"","blobs":[{"id":"ab","kind":"image","mime":"image/png","bytes":2,"state":"archived_to_deneb","alt_by":"poster"}]}"#,
            r#"{"type":"plan_update","text":"ship it"}"#,
        ];
        for raw in rows {
            let item = row_from_json(raw).expect("it loads");
            let again = serde_json::to_string(&item).unwrap();
            assert_eq!(
                row_from_json(&again).unwrap(),
                item,
                "re-read of {raw} wrote {again}"
            );
        }
    }

    /// A row this build DOES know reads by the strict reader and not a fallback: the tolerant
    /// readers sit in front of the strict ones and do not replace them.
    #[test]
    fn a_row_this_build_knows_reads_as_it_always_did() {
        let known = TranscriptItem::Assistant {
            text: "done".into(),
            tool_calls: vec![ToolCall {
                id: "c1".into(),
                name: "bash".into(),
                arguments: "{}".into(),
            }],
            truncated: true,
        };
        let raw = serde_json::to_string(&known).unwrap();
        assert_eq!(row_from_json(&raw).unwrap(), known);
        assert_eq!(row(&raw), known);
    }
}
