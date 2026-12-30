//! What the server is actually serving, asked before a test blames the tokenizer: model services
//! on this box share a port, and a wrong vocabulary only gets "Prompt contains invalid tokens".
//! [`expect`] panics, not skips, naming the served model, the expected one, and the fix.

use crate::http::{self, Endpoint};
use letibot_transcript::text::clip_bytes;

/// The model alias the server reports, or why the question could not be answered. `/props` is a
/// llama.cpp endpoint and the alias is what `--alias` set, falling back to the GGUF's own name.
pub fn served_model(endpoint: &Endpoint) -> Result<String, String> {
    let body = http::get(endpoint, "/props")
        .map_err(|e| format!("{e}"))?
        .read_to_string()
        .map_err(|e| format!("{e}"))?;
    // Deliberately not a JSON dependency for one field: `model_path` is a string
    // and this is a test-support path, not a parser anybody should rely on.
    for key in ["\"model_path\"", "\"model\""] {
        if let Some(v) = field(&body, key) {
            return Ok(v);
        }
    }
    Err(format!(
        "/props answered but named no model: {}",
        clip_bytes(&body, 200)
    ))
}

/// The model a server names for itself: `/props` if it has one, else `/v1/models`, read the way
/// the launcher reads one (`curl -sf -m 2 …/props`, `scripts/letibot`). `/props` first because it
/// names the GGUF the weights came from, which is what a vocabulary is compared against; the model
/// list's `id` is the same path or alias, so a server with no llama.cpp endpoint still names itself.
pub fn served_name(endpoint: &Endpoint) -> Result<String, String> {
    match served_model(endpoint) {
        Ok(model) => Ok(model),
        Err(why) => served_from_model_list(endpoint).ok_or(why),
    }
}

/// One name out of `/v1/models`. One value is enough: this asks WHICH model, not how many, and a
/// server with several answers the first.
fn served_from_model_list(endpoint: &Endpoint) -> Option<String> {
    let body = http::get(endpoint, "/v1/models")
        .ok()?
        .read_to_string()
        .ok()?;
    for key in ["\"id\"", "\"model\"", "\"model_path\""] {
        if let Some(name) = field(&body, key) {
            return Some(name);
        }
    }
    None
}

/// Is a model server answering at this endpoint? - the one question a test asks before it
/// spends a turn, so a live test SKIPS with a sentence rather than failing with a stack trace
/// and aborting every target after it. `SKIPPED ... THIS IS NOT A PASS` is the phrasing.
///
/// A SHORT connect comes first: an address that is black-holed must read as absent rather than as
/// a request that never comes back under the daemon's minutes-long endpoint waits.
pub fn reachable(endpoint: &Endpoint) -> bool {
    if !letibot_tokencore::apparatus::answers(&endpoint.authority()) {
        return false;
    }
    http::get(endpoint, "/props").is_ok()
}

/// Did somebody SAY where the model is? The distinction is between two states that look
/// identical at the socket: configured and refusing, which is a failure, and never meant to
/// have one, which is absent apparatus and skips.
pub fn endpoint_is_configured() -> bool {
    std::env::var_os("LETIBOT_COMPLETION_URL").is_some()
}

/// The endpoint a live test asks: `LETIBOT_COMPLETION_URL` (`HOST:PORT`, no scheme) when set,
/// else the address given.
pub fn endpoint_from_env(fallback: &str) -> Endpoint {
    let url = std::env::var("LETIBOT_COMPLETION_URL").ok();
    endpoint_of(url.as_deref(), fallback)
}

fn endpoint_of(url: Option<&str>, fallback: &str) -> Endpoint {
    let url = url.unwrap_or(fallback);
    let (host, port) = url.rsplit_once(':').expect("HOST:PORT");
    Endpoint::new(host, port.parse().expect("port"))
}

/// Should this live test skip? `true` means nothing answered and the caller returns early; the
/// line is printed here so the wording cannot drift. `LETIBOT_REQUIRE_MODEL` refuses the skip,
/// and so does `LETIBOT_REQUIRE_APPARATUS`: a skip that cannot be refused is a suite that quietly
/// stops testing, and a model server is apparatus like any other.
pub fn skip_live_test(endpoint: &Endpoint, what: &str) -> bool {
    if reachable(endpoint) {
        return false;
    }
    skip_unreachable(
        endpoint,
        what,
        endpoint_is_configured(),
        letibot_tokencore::apparatus::model_required_by_its_own_name(),
        letibot_tokencore::apparatus::required(),
    )
}

/// [`skip_live_test`]'s decision once nothing has answered, with the environment readings
/// handed in rather than read: a `set_var` in one test is seen by every other test in the binary,
/// and a `setenv` beside a C-side `getenv` is undefined behaviour.
fn skip_unreachable(
    endpoint: &Endpoint,
    what: &str,
    configured: bool,
    required_model: bool,
    required_apparatus: bool,
) -> bool {
    // A configured endpoint that refuses is a failure, not a skip: nothing answers either way,
    // so the socket cannot tell the two apart, and what can is whether the variable was SET.
    if configured {
        panic!(
            "LETIBOT_COMPLETION_URL points at {}, and nothing answers there, so {} \
             cannot run.\n\n\
             A server that was CONFIGURED and is refusing is a failure rather than a \
             skip: this run was told which endpoint to use, and it is not up. Unset \
             LETIBOT_COMPLETION_URL to let a machine that was never meant to have a \
             server skip instead, or set LETIBOT_REQUIRE_MODEL=1 to refuse both.",
            endpoint.authority(),
            what
        );
    }
    if required_model {
        panic!(
            "LETIBOT_REQUIRE_MODEL is set, and no model server answers at {}.\n\
             {what} cannot run, and this run does not accept a skip.",
            endpoint.authority()
        );
    }
    // A gate that demands apparatus refuses this too: a model server is apparatus, and the
    // gate sets `LETIBOT_REQUIRE_APPARATUS` rather than this test's own variable.
    if required_apparatus {
        letibot_tokencore::apparatus::refusal_note(&format!(
            "{what} needs a model server at {}",
            endpoint.authority()
        ));
        panic!(
            "LETIBOT_REQUIRE_APPARATUS is set, and no model server answers at {}.\n\n\
             {what} cannot run, and this run does not accept a skip. Either run it where the \
             server is, or unset LETIBOT_REQUIRE_APPARATUS to let it skip with a reason.",
            endpoint.authority()
        );
    }
    eprintln!(
        "SKIPPED: no model server at {}.\n\n\
         {what} needs one: a real turn cannot be run without it — a llama.cpp `llama-server` on \
         127.0.0.1:8080 by default, or wherever LETIBOT_COMPLETION_URL points.\n\
         Nothing was run, and THIS IS NOT A PASS.",
        endpoint.authority()
    );
    true
}

/// Does the endpoint ANSWER, and name a model other than `want`? `Some(served)` is that fact.
/// `None` is two states and both are this probe's not to interpret: the server serves `want`, or
/// nothing could be read - and an unreadable name is not to be invented here, while an absent
/// server is [`skip_live_test`]'s sentence rather than this one's.
pub fn wrong_model(endpoint: &Endpoint, want: &str) -> Option<String> {
    let served = served_name(endpoint).ok()?;
    (!matches(&served, want)).then_some(served)
}

/// The one sentence both the skip and the refusal speak, so the two cannot disagree about what
/// they saw.
fn wrong_model_says(endpoint: &Endpoint, served: &str, want: &str) -> String {
    format!(
        "the server on {} serves `{served}`, not `{want}`",
        endpoint.authority()
    )
}

/// Should this live test skip because the server that IS answering serves another model? One port,
/// any `llama-server`, and the model these tests tokenise for is exactly as absent as if nothing
/// answered - so the same door, and `LETIBOT_REQUIRE_APPARATUS` refuses it. Call it AFTER
/// [`skip_live_test`], whose sentence is absence's. A run that named its model with
/// `LETIBOT_MODEL_ALIAS` is not this case: [`expect`] refuses that one, by name.
pub fn skip_wrong_model(endpoint: &Endpoint, want: &str, what: &str) -> bool {
    let Some(served) = wrong_model(endpoint, want) else {
        // Either it serves what was asked, or nothing could be read. Either way no skip, and the
        // env is never consulted - a matching server must stay runnable under a gate demand.
        return false;
    };
    skip_wrong_model_given(
        endpoint,
        &served,
        want,
        what,
        letibot_tokencore::apparatus::model_required_by_its_own_name(),
        letibot_tokencore::apparatus::required(),
    )
}

/// [`skip_wrong_model`]'s decision with the readings handed in rather than read: a `set_var` of
/// either demand is seen by every test in the binary, and `check-test-attrs.sh` refuses a fixture
/// that sets or clears one.
fn skip_wrong_model_given(
    endpoint: &Endpoint,
    served: &str,
    want: &str,
    what: &str,
    required_model: bool,
    required_apparatus: bool,
) -> bool {
    let says = wrong_model_says(endpoint, served, want);
    if required_model {
        panic!(
            "LETIBOT_REQUIRE_MODEL is set, and {says}.\n\
             {what} cannot run, and this run does not accept a skip.",
        );
    }
    if required_apparatus {
        letibot_tokencore::apparatus::refusal_note(&format!(
            "{what} needs a model server serving {want} at {}; {says}",
            endpoint.authority()
        ));
        panic!(
            "LETIBOT_REQUIRE_APPARATUS is set, and {says}.\n\n\
             {what} cannot run, and this run does not accept a skip. Either start {want} on \
             that endpoint, or unset LETIBOT_REQUIRE_APPARATUS to let it skip with a reason.",
        );
    }
    eprintln!(
        "SKIPPED: {says}.\n\n\
         {what} tokenises for `{want}`: a request built from another model's vocabulary comes \
         back `400 Prompt contains invalid tokens`, which is true and names nothing. Start \
         `{want}` on that endpoint, or point this run at it with LETIBOT_COMPLETION_URL, \
         LETIBOT_VOCAB_GGUF and LETIBOT_MODEL_ALIAS.\n\
         Nothing was run, and THIS IS NOT A PASS.",
    );
    true
}

/// The server's context window, from `/props`, or `None` when it does not say. The wall is read
/// rather than assumed, and `None` is a real answer: a metered provider has no `/props` and its
/// window is the operator's to state, so a caller must not invent a number.
pub fn served_ctx(endpoint: &Endpoint) -> Option<u64> {
    let body = http::get(endpoint, "/props").ok()?.read_to_string().ok()?;
    // `n_ctx` sits inside `default_generation_settings`, and it is a number rather
    // than a string, so `field` - which reads quoted values - cannot serve.
    let at = body.find("\"n_ctx\"")?;
    let rest = &body[at + "\"n_ctx\"".len()..];
    let rest = rest.trim_start().strip_prefix(':')?.trim_start();
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse().ok().filter(|n| *n > 0)
}

/// The token a multimodal prompt places where its image goes, from `/props` `media_marker`. It is
/// randomised per server instance, so never hardcoded. `None` means no images on this endpoint.
pub fn served_media_marker(endpoint: &Endpoint) -> Option<String> {
    let body = http::get(endpoint, "/props").ok()?.read_to_string().ok()?;
    field(&body, "\"media_marker\"").filter(|m| !m.is_empty())
}

/// How many sequences this server decodes at once, from `/props`. Slots are its batching unit and
/// each has its own cache, so N concurrent requests are cheaper together than serialised - a
/// caller "protecting the cache" has the relationship backwards.
pub fn served_slots(endpoint: &Endpoint) -> Option<usize> {
    let body = http::get(endpoint, "/props").ok()?.read_to_string().ok()?;
    let at = body.find("\"total_slots\"")?;
    let rest = &body[at + "\"total_slots\"".len()..];
    let rest = rest.trim_start().strip_prefix(':')?.trim_start();
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse().ok().filter(|n| *n > 0)
}

/// Refuse, loudly and by name, unless the server is serving `want`. `want` is matched as a
/// substring of the reported path, because the alias is `qwen-3.8-flash-next` and the path is
/// the GGUF's file name.
pub fn expect(endpoint: &Endpoint, want: &str) {
    let served = match served_model(endpoint) {
        Ok(s) => s,
        // Not reachable is the live tests' own business - they fail on the request
        // and their failure says so. This one is only about serving the WRONG model.
        Err(e) => {
            eprintln!(
                "preflight: could not ask {}/props ({e}); letting the test fail on its own request",
                endpoint.authority()
            );
            return;
        }
    };
    if matches(&served, want) {
        return;
    }
    panic!(
        "PREFLIGHT: {} is serving `{served}`, and this test tokenises for `{want}`.\n\n\
         Nothing was run. The failure you would have got instead is `400 Prompt \
         contains invalid tokens`, which is true and names nothing: the ids are out \
         of range because they came from the other model's vocabulary, not because \
         the tokenizer is wrong.\n\n\
         These services are singletons and evict each other, so one of:\n  \
         - start `{want}` (`~/bin/qwen-flash-server`, `~/bin/qwen-dense-server`, \
         `~/bin/glm-flash-server`), or\n  \
         - point this test elsewhere with LETIBOT_COMPLETION_URL, LETIBOT_VOCAB_GGUF \
         and LETIBOT_MODEL_ALIAS.",
        endpoint.authority()
    );
}

/// Case-insensitive, and blind to the `.`/`-` split that separates an alias from a
/// file name: `qwen-3.8-flash-next` against `Qwen3.8-Flash-Next-UD-Q6_K_XL`.
pub fn matches(served: &str, want: &str) -> bool {
    let norm = |s: &str| {
        s.chars()
            .filter(|c| c.is_ascii_alphanumeric())
            .map(|c| c.to_ascii_lowercase())
            .collect::<String>()
    };
    norm(served).contains(&norm(want))
}

/// What one `/props` answer says about the model a server is serving: the GGUF path, the chat
/// template it renders with, and the media marker, from ONE probe. Every field is `Option`, and
/// each absence is its own fact - the caller refuses naming the missing thing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServedProps {
    /// The GGUF the server loaded, as it reports it - `…/GLM-5.3-Flash-UD-Q4_K_XL-00001-of-00006.gguf`.
    pub model_path: Option<String>,
    /// The chat template the server reports, verbatim, with the final newline stripped: a
    /// comparison against a shipped template therefore trims trailing whitespace on both sides,
    /// and anything else is a different template.
    pub chat_template: Option<String>,
    /// The per-process media marker, when the server has `mtmd`.
    pub media_marker: Option<String>,
}

/// Ask one endpoint's `/props` for [`ServedProps`], or name why it could not. The error carries
/// the address, which is what an operator with three units needs; the connect timeout keeps a
/// dead port to seconds rather than three minutes.
pub fn served_props(endpoint: &Endpoint) -> Result<ServedProps, String> {
    let body = http::get(endpoint, "/props")
        .map_err(|e| format!("{} did not answer /props ({e})", endpoint.authority()))?
        .read_to_string()
        .map_err(|e| {
            format!(
                "{} answered /props but the body could not be read ({e})",
                endpoint.authority()
            )
        })?;
    Ok(ServedProps {
        model_path: field(&body, "\"model_path\"").or_else(|| field(&body, "\"model\"")),
        // Through a JSON string reader, not `field`: a Jinja template is full of `"` and
        // newlines, which a JSON encoder escapes, and `field` reads to the next `"` byte. A
        // value that is not a string is an absent template rather than a parse error.
        chat_template: json_string(&body, "\"chat_template\""),
        media_marker: field(&body, "\"media_marker\""),
    })
}

// No byte comparison of templates: one edit to a model's file would refuse every switch to it.
// `Dialect::drives_template` in the harness checks the boundary literals the renderer writes.

fn field(body: &str, key: &str) -> Option<String> {
    let at = body.find(key)? + key.len();
    let rest = body.get(at..)?;
    let rest = rest.trim_start().strip_prefix(':')?.trim_start();
    let rest = rest.strip_prefix('"')?;
    let end = rest.find('"')?;
    let v = &rest[..end];
    (!v.is_empty()).then(|| v.to_string())
}

/// One JSON string value, read as its encoder wrote it - escapes decoded - or `None` when the
/// key is absent or its value is not a string. This is [`field`] for values that may CONTAIN
/// quotes, and the escape set is RFC 8259's, surrogate pairs folded.
fn json_string(body: &str, key: &str) -> Option<String> {
    let at = body.find(key)? + key.len();
    let rest = body.get(at..)?;
    let rest = rest.trim_start().strip_prefix(':')?.trim_start();
    let mut rest = rest.strip_prefix('"')?;
    let mut out = String::with_capacity(rest.len());
    loop {
        let end = rest.find(['\"', '\\'])?;
        out.push_str(&rest[..end]);
        rest = &rest[end..];
        let mut esc = rest.chars();
        let c = esc.next()?;
        rest = esc.as_str();
        match c {
            // The terminator: an unescaped quote. `c` consumed it, so there is
            // nothing to strip - `rest` already points past the value.
            '"' => return (!out.is_empty()).then_some(out),
            '\\' => {
                let e = rest.chars().next()?;
                rest = &rest[e.len_utf8()..];
                match e {
                    '"' => out.push('"'),
                    '\\' => out.push('\\'),
                    '/' => out.push('/'),
                    'b' => out.push('\u{0008}'),
                    'f' => out.push('\u{000C}'),
                    'n' => out.push('\n'),
                    'r' => out.push('\r'),
                    't' => out.push('\t'),
                    'u' => {
                        let hex = rest.get(..4)?;
                        let mut n = u32::from_str_radix(hex, 16).ok()?;
                        rest = &rest[4..];
                        // A high surrogate is only half a scalar: the next `\uXXXX` must be its
                        // low half or the pair is malformed, and a broken pair is replaced rather
                        // than failed, so the byte difference is the mismatch it should be.
                        if (0xD800..0xDC00).contains(&n)
                            && let Some(tail) = rest.strip_prefix("\\u")
                            && let Ok(low) = u32::from_str_radix(tail.get(..4)?, 16)
                            && (0xDC00..0xE000).contains(&low)
                        {
                            n = 0x10000 + ((n - 0xD800) << 10) + (low - 0xDC00);
                            rest = &tail[4..];
                        }
                        out.push(char::from_u32(n).unwrap_or('\u{FFFD}'));
                    }
                    // Not an escape RFC 8259 allows: the value is malformed, and a
                    // malformed value is an absent one rather than a guess.
                    _ => return None,
                }
            }
            _ => unreachable!("find stopped on a byte that is neither"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_alias_matches_the_gguf_file_name_it_was_loaded_from() {
        assert!(matches(
            "/home/dead/models/qwen3.8-flash-next/Qwen3.8-Flash-Next-UD-Q6_K_XL-00001-of-00006.gguf",
            "qwen-3.8-flash-next"
        ));
        assert!(matches("glm-5.3-flash", "glm-5.3-flash"));
    }

    #[test]
    fn a_live_endpoint_is_the_env_or_the_address_given() {
        assert_eq!(
            endpoint_of(Some("192.168.1.163:8080"), "127.0.0.1:8080").authority(),
            "192.168.1.163:8080"
        );
        assert_eq!(
            endpoint_of(None, "127.0.0.1:8080").authority(),
            "127.0.0.1:8080"
        );
        // The qwen4 door's /props model_path, matched by the alias its run names.
        assert!(matches(
            "/home/dead/models/Qwen4-35B-A3B/Qwen4-35B-A3B-UD-Q4_K_XL-00001-of-00002.gguf",
            "qwen4-35b-a3b"
        ));
    }

    /// The media marker is read out of a `/props` body, and its absence is an answer: a server
    /// that states one is read correctly, and one that states none is `None` rather than an
    /// empty marker that would place nothing where the picture should be.
    #[test]
    fn the_media_marker_is_read_out_of_a_props_body_or_absent() {
        let live = r#"{"modalities":{"vision":true},"media_marker":"<__media_d2QxA7RJNGYqiEAoAPVLPCHm6CPADiRe__>","n_ctx":262144}"#;
        assert_eq!(
            field(live, "\"media_marker\"").as_deref(),
            Some("<__media_d2QxA7RJNGYqiEAoAPVLPCHm6CPADiRe__>")
        );
        // An endpoint with no marker at all - a metered provider, or a server without `mtmd`.
        let visionless = r#"{"modalities":{"vision":false},"n_ctx":8192}"#;
        assert_eq!(field(visionless, "\"media_marker\""), None);
        // An empty marker is no marker: mtmd refuses it, so a caller must not treat it as one.
        assert_eq!(field(r#"{"media_marker":""}"#, "\"media_marker\""), None);
    }

    #[test]
    fn the_other_model_on_the_same_port_does_not_match() {
        // The exact pair that made eight tests fail with a message about tokens.
        assert!(!matches(
            "GLM-5.3-Flash-UD-Q4_K_XL-00001-of-00006.gguf",
            "qwen-3.8-flash-next"
        ));
    }

    #[test]
    fn the_model_is_read_out_of_a_props_body() {
        let body = r#"{"default_generation_settings":{"n_ctx":262144},"model_path":"/m/GLM-5.3-Flash.gguf"}"#;
        assert_eq!(
            field(body, "\"model_path\"").as_deref(),
            Some("/m/GLM-5.3-Flash.gguf")
        );
    }

    /// A served chat template survives the JSON it arrives in, quotes and all. Reading it with
    /// [`field`] would return the bytes before the first escaped quote and call it the
    /// document, so every dialect comparison would fail against a template never served.
    #[test]
    fn a_served_chat_template_survives_the_json_it_arrives_in() {
        // A Jinja fragment with every byte class the reader must survive: escaped
        // quotes, a backslash, newlines, tabs, and one `\\u` scalar.
        let served = "{%- if tools %}\n{{- \"tool calls\" \\ \"here\" -}}\n\t\u{2014} -}\n";
        let body = format!(
            "{{\"model_path\":\"/m/glm.gguf\",\"chat_template\":\"{}\"}}",
            served
                .replace('\\', "\\\\")
                .replace('"', "\\\"")
                .replace('\n', "\\n")
                .replace('\t', "\\t")
                .replace('\u{2014}', "\\u2014")
        );
        assert_eq!(
            json_string(&body, "\"chat_template\"").as_deref(),
            Some(served)
        );
        // The terminator is the UNescaped quote: an escaped one is content.
        assert_eq!(
            json_string(
                r#"{"chat_template":"a \"quoted\" word"}"#,
                "\"chat_template\""
            )
            .as_deref(),
            Some("a \"quoted\" word")
        );
    }

    /// A `chat_template` that is not a string is an absent one, not a parse error: a newer
    /// llama.cpp can answer the variants as an array, and absent is the honest reading, so the
    /// caller refuses naming the missing template.
    #[test]
    fn a_chat_template_that_is_not_a_string_is_absent() {
        assert_eq!(
            json_string(r#"{"chat_template":[]}"#, "\"chat_template\""),
            None
        );
        assert_eq!(
            json_string(r#"{"chat_template":42}"#, "\"chat_template\""),
            None
        );
        assert_eq!(
            json_string(r#"{"chat_template":""}"#, "\"chat_template\""),
            None
        );
        assert_eq!(json_string(r#"{"n_ctx":8192}"#, "\"chat_template\""), None);
        // A malformed escape is a malformed value: absent rather than half-read.
        assert_eq!(
            json_string(r#"{"chat_template":"a\qb"}"#, "\"chat_template\""),
            None
        );
    }
}

/// What the probe decides when a server answers with a model that is not the one asked for. The
/// fake server is the apparatus: no box can arrange two llama-servers on one port, and a test that
/// runs only where the right model is up cannot pin the sentence for a box that has the wrong one.
#[cfg(test)]
mod wrong_model_tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    /// A loopback server that answers `/props` and `/v1/models` with one model name and 404s the
    /// rest: the fact a live test's probe reads, arranged without a model. `props` false is a
    /// server with no llama.cpp endpoint at all, which leaves `/v1/models` as its only name.
    struct FakeServed {
        endpoint: Endpoint,
        /// The paths it was asked for, in order - which door the probe read, and in what order.
        asked: Arc<Mutex<Vec<String>>>,
    }

    impl FakeServed {
        fn answering(serving: &str, props: bool) -> Self {
            use std::io::{BufRead, BufReader, Write};
            use std::net::TcpListener;

            let listener =
                TcpListener::bind("127.0.0.1:0").expect("bind an ephemeral loopback port");
            let port = listener.local_addr().expect("the bound address").port();
            let asked: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
            let log = asked.clone();
            let props_body = format!(
                "{{\"default_generation_settings\":{{\"n_ctx\":8192}},\"model_path\":\"{serving}\"}}"
            );
            let list_body = format!(
                "{{\"object\":\"list\",\"data\":[{{\"id\":\"{serving}\",\"object\":\"model\"}}]}}"
            );
            std::thread::spawn(move || {
                for conn in listener.incoming() {
                    let Ok(mut conn) = conn else { continue };
                    let mut reader =
                        BufReader::new(conn.try_clone().expect("a second handle on the socket"));
                    let mut path = String::new();
                    loop {
                        let mut line = String::new();
                        if reader.read_line(&mut line).unwrap_or(0) == 0 {
                            break;
                        }
                        if path.is_empty() {
                            path = line.split_whitespace().nth(1).unwrap_or("").to_string();
                        }
                        if line == "\r\n" {
                            break;
                        }
                    }
                    log.lock().unwrap().push(path.clone());
                    let (code, body) = match path.as_str() {
                        "/props" if props => (200, props_body.as_str()),
                        "/v1/models" => (200, list_body.as_str()),
                        _ => (404, r#"{"error":"not found"}"#),
                    };
                    let head = format!(
                        "HTTP/1.1 {code} {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        if code == 200 { "OK" } else { "Not Found" },
                        body.len()
                    );
                    let _ = conn.write_all(head.as_bytes());
                    let _ = conn.write_all(body.as_bytes());
                    let _ = conn.flush();
                }
            });
            FakeServed {
                endpoint: Endpoint::new("127.0.0.1", port),
                asked,
            }
        }
    }

    /// A box runs someone else's `llama-server` on `:8080`, the probe finds "a
    /// model server", and the tests spend a turn on the wrong vocabulary. The sentence must name
    /// BOTH - which one is there, and which one was needed.
    #[test]
    fn a_server_answering_another_model_is_read_as_the_wrong_model() {
        let served = "/models/qwen4/Qwen4-35B-A3B-UD-Q4_K_XL-00001-of-00006.gguf";
        let fake = FakeServed::answering(served, true);
        assert_eq!(served_name(&fake.endpoint).ok().as_deref(), Some(served));
        assert_eq!(
            wrong_model(&fake.endpoint, "qwen-3.8-flash-next").as_deref(),
            Some(served)
        );
        assert_eq!(
            wrong_model_says(&fake.endpoint, served, "qwen-3.8-flash-next"),
            format!(
                "the server on {} serves `{served}`, not `qwen-3.8-flash-next`",
                fake.endpoint.authority()
            )
        );
        // The decision, with the two demands handed in rather than set: a skip by default, a
        // panic under either of them - a skip that cannot be refused is how a suite stops testing.
        assert!(skip_wrong_model_given(
            &fake.endpoint,
            served,
            "qwen-3.8-flash-next",
            "This test",
            false,
            false
        ));
        let demanded_model = std::panic::catch_unwind(|| {
            skip_wrong_model_given(
                &fake.endpoint,
                served,
                "qwen-3.8-flash-next",
                "This test",
                true,
                false,
            )
        })
        .is_err();
        let demanded_apparatus = std::panic::catch_unwind(|| {
            skip_wrong_model_given(
                &fake.endpoint,
                served,
                "qwen-3.8-flash-next",
                "This test",
                false,
                true,
            )
        })
        .is_err();
        assert!(
            demanded_model,
            "LETIBOT_REQUIRE_MODEL must refuse this skip"
        );
        assert!(
            demanded_apparatus,
            "LETIBOT_REQUIRE_APPARATUS must refuse a server serving the wrong model"
        );
    }

    /// The other half: the box that IS serving the model is not skipped, whatever the gate demands
    /// - the probe returns before it reads the environment.
    #[test]
    fn the_server_answering_the_model_the_test_tokenises_for_is_not_skipped() {
        let served = "/home/dead/models/qwen3.8-flash-next/Qwen3.8-Flash-Next-UD-Q6_K_XL-00001-of-00006.gguf";
        let fake = FakeServed::answering(served, true);
        assert_eq!(wrong_model(&fake.endpoint, "qwen-3.8-flash-next"), None);
        assert!(!skip_wrong_model(
            &fake.endpoint,
            "qwen-3.8-flash-next",
            "This test"
        ));
    }

    /// A server with no `/props` still names itself: `/v1/models` is the door every OpenAI-shaped
    /// server answers, and its `id` is the same path. `/props` is asked first, because it is the
    /// one that names the GGUF a vocabulary is compared against.
    #[test]
    fn a_server_with_no_props_names_itself_from_the_model_list() {
        let served = "glm-5.3-flash";
        let fake = FakeServed::answering(served, false);
        assert_eq!(served_name(&fake.endpoint).ok().as_deref(), Some(served));
        assert_eq!(
            wrong_model(&fake.endpoint, "qwen-3.8-flash-next").as_deref(),
            Some(served)
        );
        let asked = fake.asked.lock().unwrap().clone();
        assert_eq!(asked.first().map(String::as_str), Some("/props"));
        assert!(
            asked.contains(&"/v1/models".to_string()),
            "the probe never tried the model list: {asked:?}"
        );
    }

    /// Nothing answering is NOT this probe's sentence to say: an absent server is
    /// [`skip_live_test`]'s, and a probe that named a wrong model where nothing answered would
    /// print the second skip for one absence.
    #[test]
    fn an_endpoint_with_nothing_on_it_names_no_wrong_model() {
        let dead = Endpoint::new("127.0.0.1", 9);
        assert_eq!(wrong_model(&dead, "qwen-3.8-flash-next"), None);
        assert!(!skip_wrong_model(&dead, "qwen-3.8-flash-next", "This test"));
    }
}

#[cfg(test)]
mod ctx_tests {
    /// `n_ctx` is a NUMBER nested inside `default_generation_settings`, so the
    /// quoted-string reader used for `model_path` cannot find it - the parse is
    /// separate on purpose and this is what pins that.
    #[test]
    fn the_window_is_read_out_of_a_props_body() {
        let body = r#"{"default_generation_settings":{"n_ctx":262144,"n_batch":2048},"model_path":"/m/x.gguf"}"#;
        let at = body.find("\"n_ctx\"").unwrap();
        let rest = &body[at + "\"n_ctx\"".len()..];
        let rest = rest.trim_start().strip_prefix(':').unwrap().trim_start();
        let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
        assert_eq!(digits.parse::<u64>().unwrap(), 262144);
    }
}

#[cfg(test)]
mod skip_tests {
    use super::*;

    /// The distinction, tested directly, because neither state can be arranged on a box that HAS
    /// a server: the difference is made by the configuration alone, handed to
    /// [`skip_unreachable`] as a value rather than set in the environment.
    #[test]
    fn a_configured_endpoint_that_refuses_is_a_failure_and_an_unconfigured_one_skips() {
        // Port 9 (discard) is the traditional nothing-listens-here.
        let dead = Endpoint::new("127.0.0.1", 9);
        assert!(!reachable(&dead), "something answers on port 9");

        // Configured: the promise was made, so silence is a failure.
        let configured_blew =
            std::panic::catch_unwind(|| skip_unreachable(&dead, "This test", true, false, false))
                .is_err();

        // Not configured: nobody promised anything, so silence is absent apparatus.
        let unconfigured_skipped = skip_unreachable(&dead, "This test", false, false, false);

        // And a run that requires the model refuses the skip even then.
        let required_blew =
            std::panic::catch_unwind(|| skip_unreachable(&dead, "This test", false, true, false))
                .is_err();
        assert!(required_blew, "LETIBOT_REQUIRE_MODEL must refuse the skip");

        // A gate that demands apparatus refuses it too: a model server is apparatus.
        let apparatus_blew =
            std::panic::catch_unwind(|| skip_unreachable(&dead, "This test", false, false, true))
                .is_err();
        assert!(
            apparatus_blew,
            "LETIBOT_REQUIRE_APPARATUS must refuse a missing model server"
        );

        assert!(
            configured_blew,
            "a CONFIGURED endpoint that refuses must fail — otherwise the skip becomes \
             the place a real failure hides"
        );
        assert!(
            unconfigured_skipped,
            "an UNCONFIGURED endpoint that refuses must skip — that is a runner, a fresh \
             clone, or a laptop"
        );
    }
}
