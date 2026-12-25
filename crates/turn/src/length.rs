//! No output cap, and `finish_reason: length` is acted on. A turn that spent its budget
//! thinking and returned empty content must not be recorded as complete, so the two empty cases
//! produce [`LengthVerdict::HardFail`] rather than a bool a caller may ignore.

use letibot_transcript::ToolCall;

/// Why an empty `length` turn failed. Grok's `empty_reason()`, ported.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EmptyReason {
    /// No visible content and no tool calls.
    NoVisibleContent,
    /// Reasoning only - the budget went into thinking and nothing came out.
    /// This is the exact shape of the nine unnoticed rows.
    ReasoningOnly,
}

impl EmptyReason {
    pub fn as_str(&self) -> &'static str {
        match self {
            EmptyReason::NoVisibleContent => "no_visible_content",
            EmptyReason::ReasoningOnly => "reasoning_only",
        }
    }
}

/// What to do with this turn.
#[derive(Debug, Clone, PartialEq)]
pub enum LengthVerdict {
    /// The turn did not hit the limit. Nothing to decide.
    NotLength,
    /// Hard fail. Not recoverable by retrying the same request, and not
    /// recordable as a completed turn.
    HardFail(EmptyReason),
    /// Tool calls, all of whose arguments parse as complete JSON. Keep them and
    /// continue.
    ToolCallsIntact,
    /// At least one argument is truncated. The whole batch fails - none
    /// executed. Executing the intact half of a batch the model wrote as a unit is
    /// how a half-applied edit happens.
    ToolCallsTruncated { truncated: Vec<String> },
    /// Real text, cut short. Keep it, mark it truncated, continue.
    TruncatedText,
}

impl LengthVerdict {
    /// Whether this turn may be recorded as a completed one. Not `is_ok()`: the question is
    /// not "did it go well" but "am I allowed to write this down as a success", and only one
    /// of those has a defensible answer here.
    pub fn may_record_as_success(&self) -> bool {
        !matches!(
            self,
            LengthVerdict::HardFail(_) | LengthVerdict::ToolCallsTruncated { .. }
        )
    }
}

/// What the turn actually produced, as the policy needs to see it.
#[derive(Debug, Clone, Copy)]
pub struct TurnShape<'a> {
    pub visible_text: &'a str,
    pub reasoning_text: &'a str,
    pub tool_calls: &'a [ToolCall],
}

/// The length policy, in order.
pub fn classify(hit_length: bool, shape: TurnShape<'_>) -> LengthVerdict {
    if !hit_length {
        return LengthVerdict::NotLength;
    }
    let has_text = !shape.visible_text.trim().is_empty();
    let has_calls = !shape.tool_calls.is_empty();

    if !has_text && !has_calls {
        // Both empty cases fail; which one is reported is diagnostic, and the
        // distinction is worth keeping because `ReasoningOnly` names a *budget*
        // problem while `NoVisibleContent` names a generation that never started.
        return LengthVerdict::HardFail(if shape.reasoning_text.trim().is_empty() {
            EmptyReason::NoVisibleContent
        } else {
            EmptyReason::ReasoningOnly
        });
    }

    if has_calls {
        let truncated: Vec<String> = shape
            .tool_calls
            .iter()
            .filter(|c| !arguments_are_complete(&c.arguments))
            .map(|c| c.id.clone())
            .collect();
        return if truncated.is_empty() {
            LengthVerdict::ToolCallsIntact
        } else {
            LengthVerdict::ToolCallsTruncated { truncated }
        };
    }

    LengthVerdict::TruncatedText
}

/// Whether a tool call's arguments are complete JSON. Empty arguments count as complete: a
/// zero-argument tool renders `{}` or `""`, and treating that as truncation would fail every
/// no-argument call that happened to land on the limit.
fn arguments_are_complete(arguments: &str) -> bool {
    let t = arguments.trim();
    if t.is_empty() {
        return true;
    }
    serde_json::from_str::<serde_json::Value>(t).is_ok()
}

/// The message the model is told, in the tool result rather than in a log: it says what
/// happened, why, and what to do, where the model will read it.
pub fn batch_failed_notice(call_name: &str) -> String {
    format!(
        "Tool call {call_name} was cut off and not run. Send it again complete (split a large \
         write into several edits)."
    )
}

/// Bounds the salvage loop: a salvage that always retries is its own failure mode, and a
/// model that truncates once usually truncates again.
#[derive(Debug, Clone, Copy)]
pub struct SalvageBudget {
    pub cap: u32,
    streak: u32,
}

impl SalvageBudget {
    pub fn new(cap: u32) -> Self {
        SalvageBudget { cap, streak: 0 }
    }

    /// Record a `length` finish that was salvaged. `false` means the cap is spent
    /// and the caller must fail the turn rather than retry.
    pub fn salvaged(&mut self) -> bool {
        self.streak += 1;
        self.streak <= self.cap
    }

    /// Any terminal value other than `length` clears the streak.
    pub fn cleared(&mut self) {
        self.streak = 0;
    }

    pub fn streak(&self) -> u32 {
        self.streak
    }
}

impl Default for SalvageBudget {
    fn default() -> Self {
        SalvageBudget::new(3)
    }
}

/// What a context-length refusal told us, in the door's own numbers: the size it refused and the
/// window it refused against, either of which a body may carry alone. They are the DOOR's counts,
/// not this box's ledger, and a caller comparing them with its own must say which is which.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ContextLengthRefusal {
    /// What the door said it was asked for: llama.cpp's `n_prompt_tokens`, OpenAI's total of the
    /// messages and the completion together.
    pub requested: Option<u64>,
    /// The door's window: `n_ctx`, or `maximum context length`.
    pub limit: Option<u64>,
    /// The messages' share of `requested`, when the body names it apart from the completion's.
    pub prompt: Option<u64>,
}

impl ContextLengthRefusal {
    /// The refusal underneath an HTTP failure, when that failure is one. `None` for a transport
    /// fault, a 429, or a 4xx about something else - none of which is a fact about size.
    pub fn of(e: &super::HttpError) -> Option<Self> {
        let super::HttpError::Status { body, .. } = e else {
            return None;
        };
        context_length_refusal(body)
    }

    /// The prompt's size as the door counted it: the number it gave for the messages, else the one
    /// it gave for the whole request. The cap a fold sends is not in this, when the body says so.
    pub fn prompt_tokens(&self) -> Option<u64> {
        self.prompt.or(self.requested)
    }
}

/// Is this body the context wall? A provider refuses an over-long prompt with a status, which
/// lands as a backend error, so every recovery gated on a typed wall misses it. Read as fields
/// when the body is JSON (`error.type = "exceed_context_size_error"` with `n_prompt_tokens`/
/// `n_ctx`, or `error.code = "context_length_exceeded"`), else by the text's two anchors
/// (`maximum context length is`, `However, you requested`). Otherwise it does not guess.
/// The fold reads it to size its next plan, and a rolling fold to size its next pass.
pub fn context_length_refusal(body: &str) -> Option<ContextLengthRefusal> {
    // The structured half: a JSON error object with a field that NAMES the context as the
    // complaint. Both fields are read independently, since an OpenAI-shaped body carries a `type`
    // and a `code` together, so `type` cannot be the only gate.
    if let Ok(v) = serde_json::from_str::<serde_json::Value>(body) {
        let err = v.get("error")?;
        let ty = err.get("type").and_then(|t| t.as_str());
        let code = err.get("code").and_then(|c| c.as_str());
        return match () {
            // llama.cpp: the type field IS the refusal; the numbers are fields.
            _ if ty == Some("exceed_context_size_error") => Some(ContextLengthRefusal {
                requested: err.get("n_prompt_tokens").and_then(|n| n.as_u64()),
                limit: err.get("n_ctx").and_then(|n| n.as_u64()),
                prompt: None,
            }),
            // OpenAI-shaped: the code field is the refusal; the numbers are in
            // the message, spelled the same way as the plain-text body below.
            _ if code == Some("context_length_exceeded") => {
                let msg = err.get("message").and_then(|m| m.as_str()).unwrap_or("");
                Some(openai_context_numbers(msg)?)
            }
            // JSON, but about something else - `invalid_request_error` on bad
            // tokens, a quota, a model name. A backend error, not the wall.
            _ => None,
        };
    }
    // The text half: not JSON at all (the measured deepseek body), so the sentence
    // is the only carrier. Both anchors must be present - either alone is a phrase a
    // body about something else could contain.
    match openai_context_numbers(body) {
        Some(numbers) => Some(numbers),
        // llama.cpp's sentence with the JSON around it taken away. The provider client keeps
        // `error.message` and drops the fields, so the `type` that named this the wall is gone by
        // the time a caller sees the body - the words are what is left.
        None => llama_context_refusal(body),
    }
}

/// llama.cpp's own words - `request (265432 tokens) exceeds the available context size (262144
/// tokens), try increasing it` - as they reach a caller after the envelope was unwrapped. The
/// phrase is the anchor; the two numbers ride in parentheses and are read when they are there. A
/// body that carries the sentence and no numbers is still a refusal for length, and says so with
/// both fields empty.
fn llama_context_refusal(body: &str) -> Option<ContextLengthRefusal> {
    let at = body.find("exceeds the available context size")?;
    Some(ContextLengthRefusal {
        requested: paren_number(&body[..at]),
        limit: paren_number(&body[at..]),
        prompt: None,
    })
}

/// The number in the first parenthesis of `s`. A group that says `tokens` is the one llama.cpp
/// meant; a bare one is taken only when nothing said so (its older `request size (4096)` wording),
/// so the status the provider client appends behind the message cannot be mistaken for a window.
fn paren_number(s: &str) -> Option<u64> {
    let mut bare = None;
    let mut rest = s;
    while let (Some(open), Some(close)) = (rest.find('('), rest.find(')')) {
        if close < open {
            rest = &rest[close + 1..];
            continue;
        }
        let inner = rest[open + 1..close].trim();
        rest = &rest[close + 1..];
        let (digits, said_tokens) = match inner.strip_suffix("tokens") {
            Some(rest) => (rest.trim(), true),
            None => (inner, false),
        };
        match digits.parse::<u64>() {
            Ok(n) if said_tokens => return Some(n),
            Ok(n) => {
                bare.get_or_insert(n);
            }
            Err(_) => {}
        }
    }
    bare
}

/// The numbers out of an OpenAI-shaped refusal sentence: the limit, the request, and the
/// messages' share of it when the sentence gives that apart from the completion's. `None` when
/// the anchors are absent. Kept private to [`context_length_refusal`] so the text shape has one
/// spelling and one place to be narrow.
fn openai_context_numbers(body: &str) -> Option<ContextLengthRefusal> {
    let limit = number_after(body, "maximum context length is")?;
    let requested = number_after(body, "you requested")?;
    Some(ContextLengthRefusal {
        requested: Some(requested),
        limit: Some(limit),
        // `(1463497 in the messages, 0 in the completion)`: the prompt on its own, which is what
        // a fold compares its ledger with.
        prompt: number_before(body, " in the messages"),
    })
}

/// The digits immediately after `anchor`, skipping spaces - `is 1048576 tokens`,
/// `requested 1463497 tokens`. `None` when the anchor is absent or names no number,
/// because a number this box did not read is a number it must not invent.
fn number_after(body: &str, anchor: &str) -> Option<u64> {
    let at = body.find(anchor)? + anchor.len();
    let digits: String = body[at..]
        .chars()
        .skip_while(|c| c.is_whitespace())
        .take_while(|c| c.is_ascii_digit())
        .collect();
    digits.parse().ok()
}

/// The digits immediately before `anchor` - `1463497 in the messages`: the share of a total that
/// the sentence gives apart. `None` on the same terms as [`number_after`].
fn number_before(body: &str, anchor: &str) -> Option<u64> {
    let at = body.find(anchor)?;
    let mut digits: Vec<char> = body[..at]
        .chars()
        .rev()
        .skip_while(|c| c.is_whitespace())
        .take_while(|c| c.is_ascii_digit())
        .collect();
    digits.reverse();
    digits.into_iter().collect::<String>().parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call(id: &str, args: &str) -> ToolCall {
        ToolCall {
            id: id.into(),
            name: "read".into(),
            arguments: args.into(),
        }
    }

    fn wall(requested: Option<u64>, limit: Option<u64>) -> ContextLengthRefusal {
        ContextLengthRefusal {
            requested,
            limit,
            prompt: None,
        }
    }

    /// The two measured refusal bodies, with their numbers (R560): llama.cpp's JSON and deepseek's
    /// own sentence, request id and all.
    #[test]
    fn the_two_measured_refusal_bodies_are_recognised_with_their_numbers() {
        let llama = context_length_refusal(
            "{\"error\":{\"code\":400,\"message\":\"request (1504198 tokens) exceeds the available \
             context size (262144 tokens), try increasing it\",\"type\":\"exceed_context_size_error\",\
             \"n_prompt_tokens\":1504198,\"n_ctx\":262144}}",
        )
        .expect("the llama.cpp shape is the wall");
        assert_eq!(llama, wall(Some(1_504_198), Some(262_144)));
        let openai = context_length_refusal(
            "This model's maximum context length is 1048576 tokens. However, you requested \
             1463497 tokens (1463497 in the messages, 0 in the completion). Please reduce the \
             length of the messages or completion. (request_id: \
             8a448ce7-fabf-4ffa-b350-16e6ddeed6ac)",
        )
        .expect("the OpenAI sentence shape is the wall");
        assert_eq!(
            openai,
            ContextLengthRefusal {
                requested: Some(1_463_497),
                limit: Some(1_048_576),
                prompt: Some(1_463_497),
            }
        );
        // And the same refusal as JSON - OpenAI's own envelope, `code` instead
        // of `type`, the message carrying the numbers.
        let openai_json = context_length_refusal(
            "{\"error\":{\"message\":\"This model's maximum context length is 1048576 tokens. \
             However, you requested 1463497 tokens.\",\"type\":\"invalid_request_error\",\
             \"code\":\"context_length_exceeded\"}}",
        )
        .expect("the JSON spelling of the same refusal is the wall");
        assert_eq!(
            openai_json,
            ContextLengthRefusal {
                requested: Some(1_463_497),
                limit: Some(1_048_576),
                prompt: None,
            },
            "a total with no split named is still the wall, and the prompt is the total"
        );
        assert_eq!(openai_json.prompt_tokens(), Some(1_463_497));
    }

    /// What the fold is left with when the provider client has unwrapped the refusal: the client
    /// keeps `error.message` and drops the fields, so the `type` that named the wall is gone and the
    /// sentence is all that is left. R560's field failure reached the fold in exactly this shape.
    #[test]
    fn the_unwrapped_llama_sentence_is_the_wall_and_brings_its_numbers() {
        assert_eq!(
            context_length_refusal(
                "request (265432 tokens) exceeds the available context size (262144 tokens), try \
                 increasing it (400)"
            ),
            Some(wall(Some(265_432), Some(262_144))),
            "the two numbers are in parentheses, and the status the client appended is neither"
        );
        assert_eq!(
            context_length_refusal("request exceeds the available context size, try increasing it"),
            Some(wall(None, None)),
            "a door that names no numbers is still refused for length"
        );
        assert_eq!(
            context_length_refusal(
                "the request size (4096) exceeds the available context size (2048), try increasing \
                 the context size (-c flag) with a larger value (400)"
            ),
            Some(wall(Some(4096), Some(2048))),
            "llama.cpp's older wording, where the numbers are bare"
        );
        assert!(
            context_length_refusal("request (4 tokens) is malformed, try increasing nothing")
                .is_none()
        );
    }

    #[test]
    fn a_body_that_is_not_a_context_refusal_is_not_the_wall() {
        assert!(
            context_length_refusal(
                "{\"error\":{\"code\":400,\"message\":\"Prompt contains invalid tokens\",\
                 \"type\":\"invalid_request_error\"}}"
            )
            .is_none(),
            "an invalid_request_error about tokens is a backend error"
        );
        assert!(
            context_length_refusal(
                "{\"error\":{\"code\":400,\"message\":\"no such model\",\"type\":\"model_error\"}}"
            )
            .is_none(),
            "JSON about something else stays a backend error"
        );
        assert!(
            context_length_refusal("maximum context length is 4096 tokens, which you may raise")
                .is_none(),
            "a limit without a refusal of THIS prompt is documentation, not the wall"
        );
        assert!(
            context_length_refusal("you requested 1463497 tokens of quota, and the quota is spent")
                .is_none(),
            "a request size without the context anchor is a quota complaint"
        );
        assert!(
            context_length_refusal("Context size has been exceeded").is_none(),
            "a body this cannot parse is not guessed at"
        );
    }

    /// Only a status with the wall's body is the wall: a transport fault and a 429 carry no fact
    /// about size, whatever their text.
    #[test]
    fn only_a_status_with_the_walls_body_is_the_wall() {
        let status = super::super::HttpError::Status {
            code: 400,
            body: "request (265432 tokens) exceeds the available context size (262144 tokens)"
                .into(),
            retry_after: None,
        };
        assert_eq!(
            ContextLengthRefusal::of(&status),
            Some(wall(Some(265_432), Some(262_144)))
        );
        let quota = super::super::HttpError::Status {
            code: 429,
            body: "rate limit".into(),
            retry_after: None,
        };
        assert_eq!(ContextLengthRefusal::of(&quota), None);
        assert_eq!(
            ContextLengthRefusal::of(&super::super::HttpError::Io(std::io::Error::other("reset"))),
            None
        );
    }

    fn shape<'a>(text: &'a str, reasoning: &'a str, calls: &'a [ToolCall]) -> TurnShape<'a> {
        TurnShape {
            visible_text: text,
            reasoning_text: reasoning,
            tool_calls: calls,
        }
    }

    /// The nine rows, as a test.
    #[test]
    fn a_turn_that_spent_its_budget_thinking_cannot_be_recorded_as_success() {
        let v = classify(true, shape("", "a very long deliberation", &[]));
        assert_eq!(v, LengthVerdict::HardFail(EmptyReason::ReasoningOnly));
        assert!(!v.may_record_as_success());
    }

    #[test]
    fn an_empty_length_turn_fails_whatever_else_is_true_of_it() {
        assert_eq!(
            classify(true, shape("   \n ", "", &[])),
            LengthVerdict::HardFail(EmptyReason::NoVisibleContent)
        );
        assert_eq!(
            classify(true, shape("", "  ", &[])),
            LengthVerdict::HardFail(EmptyReason::NoVisibleContent)
        );
    }

    #[test]
    fn the_same_empty_turn_is_fine_when_it_did_not_hit_the_limit() {
        // Not the policy's business: an empty assistant turn that ended on EOS is a
        // An empty-content case (content: "", never null), not a length one.
        assert_eq!(
            classify(false, shape("", "thought", &[])),
            LengthVerdict::NotLength
        );
    }

    #[test]
    fn intact_tool_calls_survive_the_limit() {
        let calls = [call("c1", r#"{"path":"a"}"#), call("c2", "{}")];
        assert_eq!(
            classify(true, shape("", "", &calls)),
            LengthVerdict::ToolCallsIntact
        );
    }

    #[test]
    fn one_truncated_argument_fails_the_whole_batch_not_just_itself() {
        let calls = [
            call("c1", r#"{"path":"a"}"#),
            call("c2", r#"{"path":"very-lo"#),
        ];
        let v = classify(true, shape("", "", &calls));
        assert_eq!(
            v,
            LengthVerdict::ToolCallsTruncated {
                truncated: vec!["c2".into()]
            }
        );
        assert!(
            !v.may_record_as_success(),
            "a batch that was not executed is not a completed turn"
        );
    }

    #[test]
    fn real_text_is_kept_and_marked() {
        let v = classify(true, shape("here is half an ans", "thought", &[]));
        assert_eq!(v, LengthVerdict::TruncatedText);
        assert!(v.may_record_as_success());
    }

    #[test]
    fn the_salvage_loop_is_bounded() {
        let mut b = SalvageBudget::new(2);
        assert!(b.salvaged());
        assert!(b.salvaged());
        assert!(!b.salvaged(), "the cap is spent");
        b.cleared();
        assert!(b.salvaged());
    }

    #[test]
    fn the_notice_tells_the_model_what_to_do_and_names_the_call() {
        let n = batch_failed_notice("read_file");
        // what happened, and the one thing to do about it - not the harness's accounting.
        assert_eq!(
            n,
            "Tool call read_file was cut off and not run. Send it again complete (split a large \
             write into several edits)."
        );
        assert!(!n.contains("token limit"), "{n}");
        assert!(!n.contains("arguments may be truncated"), "{n}");
    }
}
