//! A DSML door's tool call, end to end through the stream.
//!
//! DeepSeek V4 writes its calls as a `<｜DSML｜ calls>` block in the text and its server either
//! parses it — usually echoing the block in `content` beside the `tool_calls` it made — or does not
//! parse it, leaving the block as the call's only copy. A person reading the answer must see the
//! words either way and the call must run exactly once. The block's shape is the one
//! `crates/harnessd/tests/fixtures/deepseek-v4.1-flash.jinja` tells the model to write.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::Arc;

use letibot_backend::{Completion, Finish, MessagesBackend, StreamFlow, TurnRequest};
use letibot_provider::openai::OpenAiProvider;
use letibot_provider::{Credentials, presets};
use letibot_transcript::{TranscriptItem, UserPart};

/// One `bash` call as the template tells the model to write it.
const BLOCK: &str = "<｜DSML｜ calls>\n<｜DSML｜ invoke name=\"bash\">\n\
     <｜DSML｜ parameter name=\"command\" string=\"true\">ls | head</｜DSML｜ parameter>\n\
     </｜DSML｜ invoke>\n</｜DSML｜ calls>";

/// The parsed copy of the same call, as a server that read the block sends it.
const CALL: &str = "{\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"c1\",\
     \"function\":{\"name\":\"bash\",\"arguments\":\"{\\\"command\\\":\\\"ls | head\\\"}\"}}]}}]}";

/// A chat-completions door on loopback. It answers `POST …/chat/completions` with `pieces` as
/// separate `content` chunks, then `tail` (the parsed calls, the finish, or nothing), then
/// `[DONE]`; and it answers `GET /props` with `template` when one is given, which is how a door
/// says what its model writes.
fn door(pieces: &[&str], tail: &str, template: Option<&str>) -> String {
    // Owned before the thread: the door outlives the call that made it.
    let pieces: Vec<String> = pieces.iter().map(|s| s.to_string()).collect();
    let tail = tail.to_string();
    let template = template.map(str::to_string);
    let listener = TcpListener::bind("127.0.0.1:0").expect("an ephemeral port");
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        for conn in listener.incoming() {
            let Ok(mut conn) = conn else { continue };
            let mut buf = [0u8; 8192];
            let got = conn.read(&mut buf).unwrap_or(0);
            let head = String::from_utf8_lossy(&buf[..got]).into_owned();
            let asked = |needle: &str| head.lines().next().is_some_and(|l| l.contains(needle));
            if asked("/props") {
                match &template {
                    Some(t) => {
                        let body = serde_json::json!({"chat_template": t}).to_string();
                        let _ = write!(
                            conn,
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\
                             Content-Length: {}\r\n\r\n{body}",
                            body.len()
                        );
                    }
                    None => {
                        let _ = write!(conn, "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n");
                    }
                }
                drop(conn);
                continue;
            }
            let mut body = String::new();
            for piece in &pieces {
                body.push_str(&format!(
                    "data: {}\n\n",
                    serde_json::json!({"choices": [{"delta": {"content": piece}}]})
                ));
            }
            if !tail.is_empty() {
                body.push_str(&format!("data: {tail}\n\n"));
            }
            body.push_str("data: [DONE]\n\n");
            let _ = write!(
                conn,
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\
                 Content-Length: {}\r\n\r\n{body}",
                body.len()
            );
            let _ = conn.flush();
            drop(conn);
        }
    });
    format!("http://{addr}/v1/chat/completions")
}

/// A round on the door at `url`, with the deltas collected as one string.
fn round(p: &OpenAiProvider) -> (Completion, String) {
    let items = [TranscriptItem::User {
        speaker: Default::default(),
        parts: vec![UserPart::Text {
            text: "list the files".into(),
        }],
    }];
    let req = TurnRequest {
        system: "be terse",
        tools_json: &[r#"{"name":"bash"}"#.to_string()],
        items: &items,
        tail: &[],
        max_output_tokens: Some(64),
        thinking: None,
        json: false,
    };
    let mut shown = String::new();
    let done = p
        .complete(&req, &mut |d| {
            if let letibot_backend::Delta::Text(t) = d {
                shown.push_str(t);
            }
            StreamFlow::Continue
        })
        .expect("the door answered");
    (done, shown)
}

/// The provider for a door at `url`, with no catalogue so the row is not about this machine.
fn provider(
    preset: &'static presets::Preset,
    model: &str,
    url: &str,
    hosted: bool,
) -> OpenAiProvider {
    OpenAiProvider::new(
        preset,
        Some(model),
        Credentials {
            key: "sk-test".into(),
            from: "test".into(),
            prices: Default::default(),
            url: Some(url.into()),
        },
    )
    .with_self_hosted(hosted)
    .with_catalogue(Arc::new(letibot_provider::catalogue::Catalogue::default()))
}

/// The pieces of the answer, cut so the opener and the tags fall across chunks: the stream never
/// sees a whole one.
const PIECES: [&str; 5] = [
    "Checking.\n\n<",
    "｜DSML｜ cal",
    "ls>\n<｜DSML｜ invoke name=\"bash\">\n",
    "<｜DSML｜ parameter name=\"command\" string=\"true\">ls | head</｜DSML｜ parameter>\n",
    "</｜DSML｜ invoke>\n</｜DSML｜ calls>",
];

/// A server that parsed the block and echoed it beside its own calls: the markup never reaches the
/// person, and the call is there ONCE.
#[test]
fn an_echoed_block_is_never_shown_and_the_call_runs_once() {
    let url = door(&PIECES, CALL, None);
    let (done, shown) = round(&provider(
        &presets::DEEPSEEK,
        "deepseek-v4.1-flash",
        &url,
        true,
    ));
    assert_eq!(
        shown, "Checking.\n\n",
        "the stream showed the model's words and nothing else"
    );
    assert!(!shown.contains("DSML"), "the markup leaked: {shown:?}");
    assert_eq!(done.text, "Checking.");
    assert_eq!(done.tool_calls.len(), 1, "one call, never two");
    assert_eq!(done.tool_calls[0].name, "bash");
    assert_eq!(done.tool_calls[0].arguments, r#"{"command":"ls | head"}"#);
}

/// A server that left the block in the text is a server that did not parse it: the block is the
/// call's only copy, this daemon reads it back, and the call runs from it.
#[test]
fn a_block_the_server_left_in_the_text_becomes_the_call() {
    let url = door(&PIECES, "", None);
    let (done, shown) = round(&provider(
        &presets::DEEPSEEK,
        "deepseek-v4.1-flash",
        &url,
        true,
    ));
    assert!(!shown.contains("DSML"), "the markup leaked: {shown:?}");
    assert_eq!(shown, "Checking.\n\n");
    assert_eq!(
        done.text, "Checking.",
        "the row keeps the words, not the block"
    );
    assert_eq!(
        done.tool_calls.len(),
        1,
        "the block held a call and it runs"
    );
    assert_eq!(done.tool_calls[0].name, "bash");
    assert_eq!(done.tool_calls[0].arguments, r#"{"command":"ls | head"}"#);
    assert!(!done.tool_calls[0].id.is_empty(), "the call is nameable");
    assert_eq!(
        done.finish,
        Finish::Stop,
        "the door said stop and the call is still there"
    );
}

/// A model that writes no call markup is not read at all: the same bytes, from a door whose name
/// says GLM and whose server says nothing about a template, go out as text and stay in the row.
#[test]
fn another_models_text_is_untouched_end_to_end() {
    let url = door(&PIECES, "", None);
    let (done, shown) = round(&provider(&presets::GLM, "glm-5.3-flash", &url, true));
    let all = format!("Checking.\n\n{BLOCK}");
    assert_eq!(shown, all, "every byte went out as it arrived");
    assert_eq!(done.text, all, "and the row keeps it verbatim");
    assert!(
        done.tool_calls.is_empty(),
        "no call is invented out of prose"
    );
}

/// The second signal, on a door that hides a V4 behind a name: the template its own server renders
/// is the dialect, so the block is read even though the model name says nothing.
#[test]
fn a_door_whose_template_writes_the_block_is_read_as_dsml() {
    let template = "{%- set DSML = \"｜DSML｜\" -%}\
         {{- \"<\" ~ DSML ~ \" calls>\" -}}";
    let url = door(&PIECES, "", Some(template));
    let (done, shown) = round(&provider(&presets::DEEPSEEK, "ds-v4.1", &url, true));
    assert!(!shown.contains("DSML"), "the markup leaked: {shown:?}");
    assert_eq!(done.text, "Checking.");
    assert_eq!(
        done.tool_calls.len(),
        1,
        "the server's template said the dialect, and the block became a call"
    );
}

/// A door that is not the dialect and is not hosted is never even asked for its template; and a
/// metered door whose name says V4 is read by the name alone, with no probe to make.
#[test]
fn the_name_alone_reads_a_metered_v4_door() {
    let url = door(&PIECES, CALL, None);
    let p = provider(&presets::DEEPSEEK, "deepseek-v4.1-flash", &url, false);
    assert_eq!(p.markup(), letibot_provider::dialect::Markup::Dsml);
    let (done, shown) = round(&p);
    assert_eq!(shown, "Checking.\n\n");
    assert_eq!(done.tool_calls.len(), 1);
}
