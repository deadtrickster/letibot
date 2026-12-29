//! MCP over stdio: JSON-RPC 2.0, one message per line, nothing else on stdout. No MCP library.
//! A line that does not parse is an answer (`-32700`), not the end of the server; a notification
//! gets no reply. Diagnostics go to stderr, as a stray `print!` would corrupt a JSON line.

use std::io::{BufRead, Write};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use serde_json::{Value, json};

use crate::tools::Bridge;

/// What a client that asks for the MCP revision gets. `2025-06-18` is the revision the
/// tool/`isError` shape here is written against; a client that speaks an older one still
/// reads it, because the fields it uses are the same three.
pub const PROTOCOL_VERSION: &str = "2025-06-18";

/// Serve one client, reading requests from `input` and writing answers to `output`, until the input
/// ends. Writer errors are returned: a client that closed stdout is gone.
///
/// Every request with an `id` runs on its own thread, so a slow verb never holds a quick one, and
/// one writer thread (shared with the room stream) keeps lines whole. Notifications run in order on
/// the reading thread: `notifications/initialized` re-derives holds and starts the room stream, and
/// a later call must not run before it finishes.
pub fn serve<R: BufRead, W: Write + Send>(
    mut input: R,
    output: W,
    bridge: &Bridge,
) -> std::io::Result<()> {
    let out = Mutex::new(output);
    let (push_tx, push_rx) = mpsc::channel::<Value>();
    let done = AtomicBool::new(false);
    // Answers being computed by a request's own thread. The writer stops when the input has ended
    // AND this is zero, so a result computed a moment after the last byte of input is still
    // written before the process goes its own way.
    let busy = AtomicUsize::new(0);
    let failed: Arc<Mutex<Option<std::io::Error>>> = Arc::default();
    let (done, busy) = (&done, &busy);
    let written = std::thread::scope(|scope| {
        let broke = failed.clone();
        let writer = scope.spawn(move || {
            // The stream's senders live as long as the bridge, so the channel never closes:
            // `done` is what ends this thread when the client's input does. A read loop that
            // PANICS never sets it, so a closed channel ends the thread too - otherwise `scope`
            // waits on a writer that spins for ever, and a panic hangs the client.
            loop {
                let message = match push_rx.recv_timeout(Duration::from_millis(100)) {
                    Ok(message) => message,
                    // The queue was empty for a whole tick: with the input ended and nothing in
                    // flight, nothing more can come.
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        if done.load(Ordering::SeqCst) && busy.load(Ordering::SeqCst) == 0 {
                            break;
                        }
                        continue;
                    }
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                };
                let mut w = out.lock().unwrap_or_else(|e| e.into_inner());
                if let Err(e) = write_message(&mut *w, &message) {
                    *broke.lock().unwrap_or_else(|e| e.into_inner()) = Some(e);
                    break;
                }
            }
        });
        // Held across the read loop and dropped however it leaves: a panic unwinds past the
        // `done` below, and the scope would then wait on this writer for ever.
        let ends = Ends(done);
        let (result, handlers) = read_loop(&mut input, bridge, &push_tx, busy, scope);
        // Every answer already being computed is handed to the writer before it is told to stop.
        for handler in handlers {
            // A request's thread that panicked has said so on stderr; its answer is the one thing
            // lost, and a client is not owed a hang on top of that.
            let _ = handler.join();
        }
        done.store(true, Ordering::SeqCst);
        let _ = writer.join();
        drop(ends);
        // The input ending is the client going away, and the sessions it started go with it.
        bridge.release_leases();
        result
    });
    match failed.lock().unwrap_or_else(|e| e.into_inner()).take() {
        Some(e) if written.is_ok() => Err(e),
        _ => written,
    }
}

/// One request's thread, counted: the writer must not stop while an answer is still being
/// computed, and a panic in the handler must still give the count back.
struct InFlight<'a>(&'a AtomicUsize);

impl Drop for InFlight<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Ends the writer thread when it drops, which is the one thing a panicking read loop still does.
struct Ends<'a>(&'a AtomicBool);

impl Drop for Ends<'_> {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

fn read_loop<'scope, 'env, R: BufRead>(
    input: &mut R,
    bridge: &'env Bridge,
    push: &'env mpsc::Sender<Value>,
    busy: &'env AtomicUsize,
    scope: &'scope std::thread::Scope<'scope, 'env>,
) -> (
    std::io::Result<()>,
    Vec<std::thread::ScopedJoinHandle<'scope, ()>>,
) {
    // A sender that has gone is the client leaving mid-answer: the writer thread is gone with it,
    // and so is the line.
    let mut handlers = Vec::new();
    let mut line = String::new();
    loop {
        line.clear();
        // Malformed UTF-8 is a fact about one line, not about the stream: `read_line`
        // reports it as an error and the byte has already been consumed, so the loop
        // answers with a parse error and reads on rather than ending the server.
        match input.read_line(&mut line) {
            Ok(0) => return (Ok(()), handlers),
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::InvalidData => {
                if push
                    .send(error(Value::Null, -32700, "parse error"))
                    .is_err()
                {
                    return (Ok(()), handlers);
                }
                continue;
            }
            Err(e) => return (Err(e), handlers),
        }
        if line.trim().is_empty() {
            continue;
        }
        let answer = match serde_json::from_str::<Value>(line.trim()) {
            Ok(request) if request.get("id").is_some() => {
                busy.fetch_add(1, Ordering::SeqCst);
                handlers.push(scope.spawn(move || {
                    let _counted = InFlight(busy);
                    if let Some(answer) = handle(bridge, &request) {
                        let _ = push.send(answer);
                    }
                }));
                None
            }
            Ok(request) => {
                // The relay reads the operator's verdicts off the room, and puts its own answer
                // on the same writer; off unless the config asked for it. Before the stream, so
                // the first message pushed is read by the relay too.
                if request["method"] == "notifications/initialized" {
                    bridge.watch_permissions(push.clone());
                    // The hold is the SEAT's, not this process's: a client that reconnects is a new
                    // process under the same seat id, and the sessions it started are re-derived
                    // from the store here, before the first `leticode_send`/`_stop` can name one.
                    // Said on stderr only when something was owed and could not be taken back.
                    let reclaimed = bridge.reclaim();
                    for gone in reclaimed["elsewhere"].as_array().into_iter().flatten() {
                        eprintln!("letibot-mcp: held session not re-attached: {gone}");
                    }
                }
                // The client has applied `initialize`: from here a channel notification is
                // legal, so the room's stream may start.
                if request["method"] == "notifications/initialized" && bridge.stream_rooms() {
                    let tx = push.clone();
                    // The one sentence about a room channel that is off for good goes where the
                    // operator is - into the session - and not only onto a stderr nobody reads.
                    let said = push.clone();
                    let seat = crate::rooms::handle();
                    bridge
                        .rooms()
                        .note_with(std::sync::Arc::new(move |why: &str| {
                            eprintln!("letibot-mcp: {why}");
                            let _ = said.send(crate::seat::notice(&seat, "room", why));
                        }));
                    // What this seat is on is said by the reporter `main` starts, off this thread: a
                    // room that is wedged must not hold the first notification a client sends.
                    // Every pushed line goes through the folder's `push_channel` layer: the client
                    // gets the rule's answer, in its words when it has better ones. A silenced line
                    // was still seen, so it is taken and the cursor moves past it.
                    let rules = bridge.push_rules();
                    bridge
                        .rooms()
                        .stream(std::sync::Arc::new(move |m, names_you| {
                            let decision = crate::push::room_push(&rules, m, names_you);
                            if !decision.push {
                                return true;
                            }
                            tx.send(crate::rooms::channel_notification_saying(m, &decision.text))
                                .is_ok()
                        }));
                    // And the sessions this bridge holds, so no `leticode-wait` is needed.
                    bridge.push_sessions(push.clone());
                    // And this folder's queue, so a verdict or a landing needs no waiter either.
                    bridge.push_queue(push.clone());
                    // And the seat's plan check, whose nag is a channel frame like the rest.
                    bridge.push_seat(push.clone());
                    // And a deploy that replaced this binary: the seat has to reconnect `/mcp`.
                    let (tx, seat) = (push.clone(), crate::rooms::handle());
                    std::thread::spawn(move || crate::exe_stamp::tell(tx, &seat));
                }
                handle(bridge, &request)
            }
            Err(e) => Some(error(Value::Null, -32700, &format!("parse error: {e}"))),
        };
        if let Some(answer) = answer
            && push.send(answer).is_err()
        {
            return (Ok(()), handlers);
        }
    }
}

/// The most bytes one line may be, its newline included. Claude Code kills the whole connection
/// when a stdout line passes 16 MB, losing every pending call, so this cap is a sixteenth of that;
/// 1 MiB is still more than a model could use whole.
pub const MAX_LINE: usize = 1024 * 1024;

/// One message, one line, bounded: the message itself when it fits, the cut summary of it when it
/// does not, and nothing at all for a notification, which may not be answered.
pub(crate) fn write_message<W: Write>(out: &mut W, message: &Value) -> std::io::Result<()> {
    let was = wire_len(message)?;
    if was <= MAX_LINE {
        serde_json::to_writer(&mut *out, message)?;
        out.write_all(b"\n")?;
        return out.flush();
    }
    let Some(line) = shorter(message, was) else {
        // The client keeps its connection, and the sentence about the line goes where a stdout
        // writer's own diagnostics go.
        eprintln!(
            "letibot-mcp: a {was}-byte message is over the {MAX_LINE}-byte line and was dropped"
        );
        return Ok(());
    };
    serde_json::to_writer(&mut *out, &line)?;
    out.write_all(b"\n")?;
    out.flush()
}

/// The bytes one message takes on the wire, its newline included: the number the client's cap is
/// about, measured with no buffer of the answer anywhere. This process has to hold an answer to
/// count it; it must not hold the one too big to send.
pub(crate) fn wire_len(message: &Value) -> std::io::Result<usize> {
    struct Count(usize);
    impl Write for Count {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0 += buf.len();
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut count = Count(0);
    serde_json::to_writer(&mut count, message)?;
    Ok(count.0 + 1)
}

/// What to send in a message's place, or `None` for a notification: there is no answer to cut, and
/// a notification that has no answer is not one to answer with an error either.
fn shorter(message: &Value, was: usize) -> Option<Value> {
    let id = message.get("id")?;
    let result = message.get("result")?;
    Some(match answer_text(result) {
        Some(text) => cut(id.clone(), result, text, was),
        // The guide, a document, the tool list: no text block, so no summary shape to cut to. The
        // caller loses this one call and is told why, instead of the connection.
        None => error(
            id.clone(),
            -32603,
            &format!(
                "this answer was {was} bytes and this server puts at most {MAX_LINE} on one line; \
                 it is not a tool result, so there is no summary to cut it to"
            ),
        ),
    })
}

/// The one text block an MCP tool result carries, when this result is one.
fn answer_text(result: &Value) -> Option<&str> {
    result
        .get("content")?
        .as_array()?
        .first()?
        .get("text")?
        .as_str()
}

/// The rule's answer: the head of the answer, led by a sentence saying how big it was, what the
/// bound is and how to ask for less, and carrying the numbers. The head shrinks until the line fits,
/// because escaping inflates a head nobody measured; the id and `isError` are the caller's own, so
/// a cut is not a failure.
fn cut(id: Value, result: &Value, text: &str, was: usize) -> Value {
    let said = format!(
        "[cut: this answer was {was} bytes and this server puts at most {MAX_LINE} on one line, so \
         the rest was not sent; what follows is the beginning of it. Ask for less: a smaller \
         `limit`, a narrower filter, or the summary rather than the rows.]\n"
    );
    let mut keep = text.len().min(MAX_LINE.saturating_sub(said.len() + 256));
    loop {
        let cut = json!({
            "jsonrpc": "2.0",
            "id": id.clone(),
            "result": {
                "content": [{ "type": "text", "text": format!("{said}{}", head(text, keep)) }],
                "isError": result.get("isError").cloned().unwrap_or(json!(false)),
                "cut": { "bytes": was, "bound": MAX_LINE, "kept": keep },
            },
        });
        if keep == 0 || wire_len(&cut).is_ok_and(|n| n <= MAX_LINE) {
            return cut;
        }
        keep /= 2;
    }
}

/// The first `keep` bytes of `text`, on a character boundary: a cut through the middle of a
/// multi-byte character is not a string.
fn head(text: &str, keep: usize) -> &str {
    if text.len() <= keep {
        return text;
    }
    let mut at = keep;
    while at > 0 && !text.is_char_boundary(at) {
        at -= 1;
    }
    &text[..at]
}

/// What `initialize` offers under `capabilities.experimental`: the channel, always, and the
/// permission relay when the config asked for it.
fn capabilities(bridge: &Bridge) -> Value {
    let mut experimental = serde_json::Map::new();
    experimental.insert("claude/channel".into(), json!({}));
    if bridge.relays_permissions() {
        experimental.insert(crate::relay::CAPABILITY.into(), json!({}));
    }
    Value::Object(experimental)
}

/// One request in, at most one message out.
fn handle(bridge: &Bridge, request: &Value) -> Option<Value> {
    let Some(method) = request.get("method").and_then(Value::as_str) else {
        // Not a request at all: no method. An `id` makes it answerable, and a JSON-RPC
        // invalid-request is the answer; without one there is nobody to tell.
        return request
            .get("id")
            .map(|id| error(id.clone(), -32600, "invalid request: no `method`"));
    };
    let id = request.get("id").cloned();
    let params = request.get("params").cloned().unwrap_or(Value::Null);
    let result = match method {
        "initialize" => Some(json!({
            "protocolVersion": PROTOCOL_VERSION,
            // `claude/channel` lets Claude Code start a turn on a room message; a client without
            // the flag ignores it. The relay capability is declared only when configured, since it
            // lets anyone who can reply through the room approve tool use here.
            "capabilities": {
                "tools": {},
                // The three documents the guide defers to. No `listChanged`: the set is what this
                // build embedded and it never moves at run time.
                "resources": {},
                "experimental": capabilities(bridge),
            },
            // The guide, said once at connect: what a seat is, what the rooms and the sessions
            // expect, and the three documents to read on demand. A tool's description is one line
            // because this page carries the rules.
            "instructions": crate::guide::text(&crate::rooms::handle()),
            "serverInfo": {
                "name": "letibot-mcp",
                "version": env!("CARGO_PKG_VERSION"),
            },
        })),
        // A notification, by contract: the client says it has applied `initialize`. There
        // is nothing to do and nothing to answer.
        "notifications/initialized" | "notifications/cancelled" => return None,
        // Claude Code's own permission prompt: a notification, answered in the room and not on
        // the wire. Nothing is owed here even for a request this build cannot read.
        crate::relay::REQUEST => {
            bridge.permission_request(&params);
            return None;
        }
        // A verdict from Claude Code is not a method this server takes: it sends them, never
        // receives them, and a client that sends one is asking for nothing.
        crate::relay::VERDICT => return None,
        "ping" => Some(json!({})),
        "tools/list" => Some(crate::tools::list_with(bridge)),
        "resources/list" => Some(crate::docs::list()),
        "resources/read" => match resources_read(&params) {
            Ok(result) => Some(result),
            Err((code, message)) => return id.map(|id| error(id, code, &message)),
        },
        "tools/call" => match call_tool(bridge, &params) {
            Ok(result) => Some(result),
            // A caller's mistake is the protocol's to report, and the id is the only way the
            // client learns which request it was.
            Err((code, message)) => return id.map(|id| error(id, code, &message)),
        },
        _ => {
            // -32601 is the JSON-RPC code for a method this peer does not serve, and it is
            // the one a client uses to decide the server predates a feature. A notification
            // naming an unknown method is silence, like every other notification.
            let id = id?;
            return Some(error(id, -32601, &format!("method not found: {method}")));
        }
    };
    let id = id?;
    Some(json!({ "jsonrpc": "2.0", "id": id, "result": result.unwrap_or(Value::Null) }))
}

/// `resources/read`: the document a uri names. A uri this build does not publish is a caller's
/// mistake (`-32602`) carrying the list, the same shape `tools/call` gives an unknown tool.
fn resources_read(params: &Value) -> Result<Value, (i64, String)> {
    let Some(uri) = params.get("uri").and_then(Value::as_str) else {
        return Err((-32602, "resources/read needs a `uri`".into()));
    };
    crate::docs::read(uri).ok_or_else(|| {
        let served: Vec<&str> = crate::docs::RESOURCES.iter().map(|r| r.uri).collect();
        (
            -32602,
            format!(
                "unknown resource `{uri}`; this build serves {}",
                served.join(", ")
            ),
        )
    })
}

/// `tools/call`: run the verb and wrap what it said. A caller's mistake (unknown tool, missing
/// name) is a JSON-RPC error `-32602`; a tool that ran and failed is `isError: true`, since an
/// error object would look like a broken server.
///
/// The wire names no session: `tools/call` carries a tool and its arguments, so WHO ASKED is not on
/// it. The caller is this bridge's own seat - the Claude Code conversation this server was started
/// for - and that is what `leticode_start` files a session it opens under ([`Bridge::caller`]).
fn call_tool(bridge: &Bridge, params: &Value) -> Result<Value, (i64, String)> {
    let Some(name) = params.get("name").and_then(Value::as_str) else {
        return Err((-32602, "tools/call needs a `name`".into()));
    };
    if !crate::tools::names_with(bridge).iter().any(|n| n == name) {
        if let Some(note) = letibot_tools::retired::note(
            name,
            "Use the room tools to speak to other sessions: `room_say`, `room_dm`, `room_ask` \
             and `room_read`.",
        ) {
            return Err((-32602, note));
        }
        return Err((
            -32602,
            format!(
                "unknown tool `{name}`; this build serves {}",
                crate::tools::names_with(bridge).join(", ")
            ),
        ));
    }
    let args = params
        .get("arguments")
        .cloned()
        .filter(|v| v.is_object())
        .unwrap_or_else(|| json!({}));
    Ok(match crate::tools::call(bridge, name, &args) {
        Ok(value) => text(
            with_update_notice(with_unanswered(bridge, value)).to_string(),
            false,
        ),
        Err(why) => text(why, true),
    })
}

/// A room message raised again and still unseen rides the next result of any tool: the channel
/// may be the thing that dropped it, and a tool result always reaches the model.
fn with_unanswered(bridge: &Bridge, value: Value) -> Value {
    let Some(lines) = bridge.rooms().take_unanswered() else {
        return value;
    };
    match value {
        Value::Object(mut o) => {
            o.insert("room_unanswered".into(), lines);
            Value::Object(o)
        }
        other => json!({ "result": other, "room_unanswered": lines }),
    }
}

/// The once-per-build notice that this bridge's executable was replaced, when the channel has not
/// already said it.
fn with_update_notice(value: Value) -> Value {
    let Some(notice) = crate::exe_stamp::watch().take_notice() else {
        return value;
    };
    match value {
        Value::Object(mut o) => {
            o.insert("bridge_notice".into(), json!(notice));
            Value::Object(o)
        }
        other => json!({ "result": other, "bridge_notice": notice }),
    }
}

/// An MCP tool result: one text block holding the JSON (or the sentence), and whether it is
/// a failure.
fn text(body: String, is_error: bool) -> Value {
    json!({
        "content": [{ "type": "text", "text": body }],
        "isError": is_error,
    })
}

pub(crate) fn error(id: Value, code: i64, message: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": { "code": code, "message": message },
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    /// Feed a whole session in and hand back the lines it answered.
    fn run(lines: &[&str]) -> Vec<Value> {
        run_with(lines, &Bridge::new())
    }

    /// The same over a bridge of the test's own - one that names its own store, so a listing test
    /// never reads the box's live sessions.
    fn run_with(lines: &[&str], bridge: &Bridge) -> Vec<Value> {
        let input = lines.join("\n") + "\n";
        let mut out: Vec<u8> = Vec::new();
        serve(Cursor::new(input.into_bytes()), &mut out, bridge).expect("serve");
        String::from_utf8(out)
            .expect("utf-8")
            .lines()
            .map(|l| serde_json::from_str(l).expect("every answer is one JSON line"))
            .collect()
    }

    /// A retired tool is not listed, and a client that still names one is told so and pointed at
    /// the room tools rather than handed the whole list.
    #[test]
    fn a_retired_tool_is_not_served_and_its_call_points_at_the_room() {
        let bridge = Bridge::new();
        for name in letibot_tools::retired::RETIRED {
            assert!(
                !crate::tools::names_with(&bridge).iter().any(|n| n == name),
                "the bridge serves `{name}`"
            );
            let (code, said) =
                call_tool(&bridge, &json!({"name": name})).expect_err("a retired tool is refused");
            assert_eq!(code, -32602);
            assert!(said.contains("is retired"), "{said}");
            assert!(said.contains("`room_say`"), "{said}");
        }
    }

    /// The budget is for this build's own words. The seat handle is `cc@<folder>:<name>` out of the
    /// working folder, so a long worktree would otherwise decide whether the test passes.
    const HANDLE: &str = "cc@host:seat";

    /// `text` with the seat handle stood in for by a fixed-length one, for a byte budget.
    fn budgeted(text: &str) -> String {
        text.replace(&crate::rooms::handle(), HANDLE)
    }

    /// `initialize` answers the revision, the capabilities and the name, then the guide - the
    /// fields a client reads before it sends anything else.
    #[test]
    fn initialize_answers_the_revision_and_names_the_server() {
        let answers = run(&[
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#,
            r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
        ]);
        assert_eq!(
            answers.len(),
            1,
            "a notification gets no answer: {answers:?}"
        );
        let r = &answers[0];
        assert_eq!(r["id"], 1);
        assert_eq!(r["result"]["protocolVersion"], "2025-06-18");
        assert!(r["result"]["capabilities"]["tools"].is_object(), "{r}");
        assert!(
            r["result"]["capabilities"]["resources"].is_object(),
            "the documents are advertised: {r}"
        );
        assert_eq!(r["result"]["serverInfo"]["name"], "letibot-mcp");
        let said = r["result"]["instructions"].as_str().unwrap_or("");
        let me = crate::rooms::handle();
        assert!(
            said.contains(&format!(
                "As `{me}` you see `host`, your project's room, dms"
            )),
            "{said}"
        );
        assert!(!said.contains("every room"), "no room is its own: {said}");
    }

    /// The guide is where the rules live, so its cap is a sanity bound on one prose page and not a
    /// budget for a tool's description. It names every document this server serves on demand.
    #[test]
    fn the_guide_is_the_rules_and_names_the_documents() {
        let answers = run(&[r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#]);
        let said = answers[0]["result"]["instructions"].as_str().unwrap_or("");
        let counted = budgeted(said);
        assert!(
            counted.len() <= 32 * 1024,
            "{} bytes of instructions",
            counted.len()
        );
        assert!(!said.contains('\u{2014}'), "no em dash: {said}");
        for resource in crate::docs::RESOURCES {
            assert!(said.contains(resource.uri), "{said}");
        }
    }

    /// A description is ONE line saying what the tool does. The rules, the examples and the
    /// examples' consequences are the guide's, which every context carries once instead.
    #[test]
    fn every_description_is_one_line_and_the_whole_set_is_small() {
        let answers = run(&[r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#]);
        let tools = answers[0]["result"]["tools"].as_array().expect("tools");
        let mut total = 0;
        let mut longest = String::new();
        for t in tools {
            let d = t["description"].as_str().unwrap_or("");
            assert!(!d.is_empty(), "{} has no description", t["name"]);
            assert!(
                !d.contains("\n") && !d.contains("  "),
                "{} is more than one line: {d}",
                t["name"]
            );
            assert!(!d.contains('\u{2014}'), "no em dash: {d}");
            assert!(d.len() <= 200, "{}: {} bytes: {d}", t["name"], d.len());
            if d.len() > longest.len() {
                longest = d.to_string();
            }
            total += d.len();
        }
        assert!(
            total < 4000,
            "{total} bytes of descriptions for 39 tools, against 15079 before they were one \
             liners (longest: {longest})"
        );
    }

    /// The standing rule is said once per context: in the guide, and in no tool's description,
    /// which every context also carries.
    #[test]
    fn the_standing_rule_is_said_once_and_only_in_the_guide() {
        let rule = letibot_tools::builtins::room::STANDING_RULE;
        let answers = run(&[r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#]);
        let said = answers[0]["result"]["instructions"].as_str().unwrap_or("");
        let mut count = said
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .matches(rule)
            .count();
        let mut bytes = 0;
        for t in crate::rooms::tool_list() {
            let d = budgeted(&t.to_string());
            count += d.matches(rule).count();
            assert!(!d.contains("hold something"), "{d}");
            bytes += budgeted(t["description"].as_str().unwrap_or("")).len();
        }
        assert_eq!(count, 1, "the rule is said once");
        assert!(
            bytes < 1000,
            "{bytes} bytes of room tool descriptions, against 1995 when the rules rode in them"
        );
    }

    /// Every tool this build serves, each with a schema - the design's table, and the shape MCP
    /// requires: the leticode verbs, the seat's own todo tools and its jobs, and the room's thirteen.
    #[test]
    fn tools_list_lists_every_tool_with_a_schema() {
        let answers = run(&[r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#]);
        let tools = answers[0]["result"]["tools"].as_array().expect("tools");
        assert_eq!(tools.len(), 45, "{:?}", answers[0]);
        for t in tools {
            assert!(t["name"].is_string(), "{t}");
            assert!(t["description"].is_string(), "{t}");
            assert_eq!(t["inputSchema"]["type"], "object", "{t}");
        }
        // `leticode_events` is published with its cursor's own schema, not a bare object.
        let events = tools
            .iter()
            .find(|t| t["name"] == "leticode_events")
            .expect("leticode_events is in tools/list");
        assert_eq!(
            events["inputSchema"]["properties"]["since"]["type"],
            "integer"
        );
        assert_eq!(&events["inputSchema"]["required"], &json!(["session"]));
        // `leticode_attach` publishes the default that makes it a watcher, so a client that omits
        // `watch_only` has been told what it gets.
        let attach = tools
            .iter()
            .find(|t| t["name"] == "leticode_attach")
            .expect("leticode_attach is in tools/list");
        assert_eq!(
            &attach["inputSchema"]["required"],
            &json!(["worktree", "session"])
        );
        assert_eq!(
            attach["inputSchema"]["properties"]["watch_only"]["type"],
            "boolean"
        );
        // `leticode_transcript` publishes its cursor and its cap, so a client can see that `since` is
        // the number the last answer handed back rather than a seq or a row id.
        let transcript = tools
            .iter()
            .find(|t| t["name"] == "leticode_transcript")
            .expect("leticode_transcript is in tools/list");
        assert_eq!(
            transcript["inputSchema"]["properties"]["since"]["type"],
            "integer"
        );
        assert_eq!(&transcript["inputSchema"]["required"], &json!(["session"]));
        // And `leticode_mode` takes a point and nothing else: there is no argument through which
        // a caller could consent on somebody's behalf.
        let mode = tools
            .iter()
            .find(|t| t["name"] == "leticode_mode")
            .expect("leticode_mode is in tools/list");
        assert_eq!(
            &mode["inputSchema"]["required"],
            &json!(["session", "mode"])
        );
        // A collect is asked for by the names a placement was made from, so the two that cannot be
        // inferred - the session and the host - are required and the folder is not.
        let collect = tools
            .iter()
            .find(|t| t["name"] == "leticode_collect")
            .expect("leticode_collect is in tools/list");
        assert_eq!(
            &collect["inputSchema"]["required"],
            &json!(["session", "host"])
        );
        assert_eq!(
            collect["inputSchema"]["properties"]["vm"]["type"],
            "boolean"
        );
    }

    /// A method this server does not serve is `-32601`, carrying the client's id so the
    /// caller knows which request failed.
    #[test]
    fn an_unknown_method_is_method_not_found() {
        let answers = run(&[r#"{"jsonrpc":"2.0","id":9,"method":"prompts/list"}"#]);
        assert_eq!(answers[0]["error"]["code"], -32601, "{:?}", answers[0]);
        assert_eq!(answers[0]["id"], 9);
        assert!(
            answers[0]["error"]["message"]
                .as_str()
                .unwrap()
                .contains("prompts/list"),
            "{:?}",
            answers[0]
        );
    }

    /// A line that does not parse is a parse error and the server keeps going - the
    /// next request on the next line is answered normally. This is the difference between a
    /// client that sees one bad message and a client whose server died.
    #[test]
    fn a_malformed_line_is_a_parse_error_and_the_server_keeps_going() {
        let answers = run(&[
            r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#,
            "{ this is not json",
            r#"{"jsonrpc":"2.0","id":2,"method":"initialize","params":{}}"#,
        ]);
        assert_eq!(answers.len(), 3, "{answers:?}");
        // By ID and not by position: each request is answered as it finishes, so the order
        // two answers come back in is the server's business, and what a client pairs is the id it
        // sent. The parse error carries `null`, which is what makes it findable here.
        let by_id = |id: u64| {
            answers
                .iter()
                .find(|a| a["id"] == json!(id))
                .unwrap_or_else(|| panic!("no answer for id {id}: {answers:?}"))
        };
        assert!(by_id(1)["result"]["tools"].is_array(), "{answers:?}");
        let broken = answers
            .iter()
            .find(|a| a["id"].is_null())
            .unwrap_or_else(|| panic!("no parse error among the answers: {answers:?}"));
        assert_eq!(broken["error"]["code"], -32700, "{broken:?}");
        assert!(
            by_id(2)["result"]["protocolVersion"].is_string(),
            "the server answered the next line: {answers:?}"
        );
    }

    /// One `tools/call` request line, built rather than spelled: the shape a client sends
    /// is `{"jsonrpc","id","method","params":{"name","arguments"}}` and a test that
    /// hand-wrote it across two lines would be sending two requests.
    fn call_request(id: u64, name: &str, args: Value) -> String {
        json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "tools/call",
            "params": { "name": name, "arguments": args },
        })
        .to_string()
    }

    /// A `tools/call` naming a tool this build lacks is `-32602` with the list in the message: the
    /// caller's mistake, not a failed tool. `isError: true` would read as *the tool failed* and
    /// spend a retry round.
    #[test]
    fn an_unknown_tool_is_an_invalid_params_error_with_the_list() {
        let req = call_request(3, "leticode_nope", json!({}));
        let answers = run(&[&req]);
        let r = &answers[0];
        assert_eq!(r["error"]["code"], -32602, "{r}");
        assert_eq!(r["id"], 3, "the id says which request failed");
        assert!(r["result"].is_null(), "and there is no tool result: {r}");
        let message = r["error"]["message"].as_str().expect("message");
        assert!(message.contains("leticode_nope"), "{message}");
        assert!(message.contains("leticode_start"), "{message}");
    }

    /// The other caller's mistake the module names: a `tools/call` with no `name` at all.
    #[test]
    fn a_tools_call_with_no_name_is_an_invalid_params_error() {
        let req = json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "tools/call",
            "params": { "arguments": {} },
        })
        .to_string();
        let answers = run(&[&req]);
        assert_eq!(answers[0]["error"]["code"], -32602, "{:?}", answers[0]);
        assert!(
            answers[0]["error"]["message"]
                .as_str()
                .unwrap()
                .contains("name"),
            "{:?}",
            answers[0]
        );
    }

    /// A tool that runs and refuses (here: a session this bridge does not hold) answers
    /// with `isError` and a sentence, and the JSON is a string as MCP requires.
    #[test]
    fn a_tool_that_refuses_answers_iserror_with_a_sentence() {
        let req = call_request(4, "leticode_status", json!({ "session": "s-nope" }));
        let answers = run(&[&req]);
        let r = &answers[0];
        assert_eq!(r["result"]["isError"], true, "{r}");
        let text = r["result"]["content"][0]["text"].as_str().expect("text");
        assert!(text.contains("s-nope"), "{text}");
    }

    /// Every tool that takes a `session` takes the session's name too: the refusal for a session
    /// this bridge does not hold names the resolved id, so the name reached the lookup as the id.
    #[test]
    fn a_session_name_is_resolved_before_the_lookup() {
        use letibot_tokencore::store::{SessionRecord, Store};
        let dir = std::env::temp_dir().join(format!("mcp-names-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("sessions.db");
        {
            let s = Store::open(&db).unwrap();
            for (id, ws, title) in [
                ("s-100", "/w/here", "Stroppy Conformity"),
                ("s-200", "/w/other", "elsewhere"),
            ] {
                s.put_session(&SessionRecord {
                    id: id.into(),
                    title: Some(title.into()),
                    model_id: "m".into(),
                    dialect_sha: "d".into(),
                    workspace_root: ws.into(),
                    owner: "op".into(),
                    approvers: vec![],
                    role: None,
                    parent_session_id: None,
                })
                .unwrap();
            }
        }
        let bridge = Bridge::new().with_names(&db, "/w/here");
        let ask = |tool: &str, name: &str| -> String {
            let args = match tool {
                "leticode_send" => json!({ "session": name, "text": "hi" }),
                "leticode_mode" => json!({ "session": name, "mode": "plan" }),
                "leticode_model" => json!({ "session": name, "model": "glm" }),
                _ => json!({ "session": name }),
            };
            let answers = {
                let input = call_request(1, tool, args) + "\n";
                let mut out: Vec<u8> = Vec::new();
                serve(Cursor::new(input.into_bytes()), &mut out, &bridge).expect("serve");
                String::from_utf8(out).unwrap()
            };
            let r: Value = serde_json::from_str(answers.lines().next().unwrap()).unwrap();
            assert_eq!(r["result"]["isError"], true, "{r}");
            r["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .to_string()
        };
        for tool in [
            "leticode_status",
            "leticode_send",
            "leticode_transcript",
            "leticode_model",
            "leticode_stop",
        ] {
            let said = ask(tool, "stroppy-conformity");
            assert!(said.contains("`s-100`"), "{tool}: {said}");
        }
        let said = ask("leticode_status", "elsewhere");
        assert!(
            said.contains("`elsewhere`"),
            "another folder's name is not resolved: {said}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `leticode_attach` and `leticode_collect` name a folder, and a name is resolved there too.
    #[test]
    fn a_name_is_resolved_in_the_folder_a_call_names() {
        use letibot_tokencore::store::{SessionRecord, Store};
        let dir = std::env::temp_dir().join(format!("mcp-names-folder-{}", std::process::id()));
        let proj = dir.join("proj");
        std::fs::create_dir_all(&proj).unwrap();
        let proj = std::fs::canonicalize(&proj).unwrap();
        let db = dir.join("sessions.db");
        {
            let s = Store::open(&db).unwrap();
            s.put_session(&SessionRecord {
                id: "s-300".into(),
                title: Some("fix-parser".into()),
                model_id: "m".into(),
                dialect_sha: "d".into(),
                workspace_root: proj.display().to_string(),
                owner: "op".into(),
                approvers: vec![],
                role: None,
                parent_session_id: None,
            })
            .unwrap();
        }
        let bridge = Bridge::new().with_names(&db, "/w/elsewhere");
        assert_eq!(
            bridge.resolve_session("fix-parser", None).unwrap(),
            "fix-parser",
            "not in the bridge's own folder"
        );
        assert_eq!(
            bridge
                .resolve_session("fix-parser", Some(&proj.display().to_string()))
                .unwrap(),
            "s-300"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `leticode_list` on a bridge holding nothing is `isError: false` with an empty list -     /// a listing is a question, and "none" is an answer.
    #[test]
    fn a_listing_of_nothing_is_not_an_error() {
        // The bridge names a store of its own, or `reclaim` re-derives the box's live
        // sessions and the empty listing comes back with them in it.
        let dir = std::env::temp_dir().join(format!("letibot-mcp-list-{}", std::process::id()));
        let bridge = Bridge::new().with_names(dir.join("sessions.db"), &dir);
        let req = call_request(5, "leticode_list", json!({}));
        let answers = run_with(&[&req], &bridge);
        let r = &answers[0];
        assert_eq!(r["result"]["isError"], false, "{r}");
        let body: Value =
            serde_json::from_str(r["result"]["content"][0]["text"].as_str().expect("text"))
                .expect("the content text is JSON");
        assert_eq!(body["sessions"].as_array().map(|v| v.len()), Some(0));
    }

    /// A blank line is silence, not a request: the client may write one and no answer is
    /// owed.
    #[test]
    fn a_blank_line_is_not_a_request() {
        let answers = run(&["", "   ", r#"{"jsonrpc":"2.0","id":7,"method":"ping"}"#]);
        assert_eq!(answers.len(), 1, "{answers:?}");
        assert_eq!(answers[0]["id"], 7);
    }

    /// Every line this server writes is bounded, and the bound is one rule in the writer
    /// rather than a promise each tool keeps. A client reads one JSON-RPC message per line and
    /// drops the CONNECTION - every pending call with it - when a line passes 16 MB, so an answer
    /// that would is cut to a summary saying what was cut and how to ask for less.
    #[test]
    fn an_answer_over_the_line_bound_is_cut_and_says_what_was_cut() {
        let big = "x".repeat(20 * 1024 * 1024);
        let message = json!({
            "jsonrpc": "2.0",
            "id": 7,
            "result": { "content": [{ "type": "text", "text": big }], "isError": false },
        });
        let mut out: Vec<u8> = Vec::new();
        let wanted = serde_json::to_vec(&message).expect("json").len() + 1;
        write_message(&mut out, &message).expect("a line");
        assert!(
            out.len() <= MAX_LINE,
            "{} bytes on one line, and the client drops the connection past 16 MB",
            out.len()
        );
        let answer: Value = serde_json::from_slice(out.trim_ascii()).expect("one JSON line");
        assert_eq!(answer["id"], 7, "the client still knows which call it was");
        assert_eq!(answer["result"]["isError"], false, "a cut is not a failure");
        let text = answer["result"]["content"][0]["text"]
            .as_str()
            .expect("text");
        assert!(text.contains("cut"), "it says what happened: {text:.200}");
        assert!(
            text.contains("limit"),
            "and how to ask for less: {text:.200}"
        );
        assert_eq!(
            answer["result"]["cut"]["bytes"].as_u64(),
            Some(wanted as u64),
            "the size it would have been: {}",
            answer["result"]["cut"]
        );
    }

    /// A message that fits is written byte for byte: the rule only spends anything on an answer
    /// that would not have arrived at all.
    #[test]
    fn an_answer_under_the_bound_is_written_as_it_is() {
        let message = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "result": { "content": [{ "type": "text", "text": "{}" }], "isError": false },
        });
        let mut out: Vec<u8> = Vec::new();
        write_message(&mut out, &message).expect("a line");
        let mut wanted = serde_json::to_vec(&message).expect("json");
        wanted.push(b'\n');
        assert_eq!(out, wanted);
    }

    /// A tool result has a summary shape to be cut to. Nothing else has: a result that is not one
    /// (a document, the tool list, the guide) is answered with an error naming its size, because
    /// the caller losing one call is the point, and the connection surviving is the whole rule.
    #[test]
    fn a_result_with_no_summary_shape_becomes_an_error_naming_its_size() {
        let big = json!({ "text": "x".repeat(2 * 1024 * 1024) });
        let message = json!({ "jsonrpc": "2.0", "id": 4, "result": big });
        let mut out: Vec<u8> = Vec::new();
        let wanted = wire_len(&message).expect("a size");
        write_message(&mut out, &message).expect("a line");
        assert!(out.len() <= MAX_LINE, "{} bytes", out.len());
        let answer: Value = serde_json::from_slice(out.trim_ascii()).expect("one JSON line");
        assert_eq!(answer["id"], 4);
        let said = answer["error"]["message"].as_str().expect("a sentence");
        assert!(
            said.contains(&wanted.to_string()),
            "the size it would have been, {wanted}: {said}"
        );
    }

    /// A NOTIFICATION over the bound is dropped, not answered and not sent: JSON-RPC has no answer
    /// to a notification, and an over-long line is the one thing that costs the connection.
    #[test]
    fn a_notification_over_the_bound_is_dropped_rather_than_answered() {
        let message = json!({
            "jsonrpc": "2.0",
            "method": "notifications/claude/channel",
            "params": { "content": "x".repeat(2 * 1024 * 1024) },
        });
        let mut out: Vec<u8> = Vec::new();
        write_message(&mut out, &message).expect("no line");
        assert!(out.is_empty(), "{} bytes were written", out.len());
    }

    /// A read loop that PANICS must end the server, not leave it waiting on its writer: `done` is a
    /// line the panic never reaches, and the writer would then spin on it for ever.
    #[test]
    fn a_panicking_read_loop_ends_the_server_instead_of_hanging() {
        struct Boom;
        impl std::io::Read for Boom {
            fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
                panic!("the client's input panicked")
            }
        }
        impl BufRead for Boom {
            fn fill_buf(&mut self) -> std::io::Result<&[u8]> {
                panic!("the client's input panicked")
            }
            fn consume(&mut self, _: usize) {}
        }
        let said = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            serve(Boom, Vec::new(), &Bridge::new())
        }));
        assert!(
            said.is_err(),
            "the panic comes back to whoever called `serve`"
        );
    }
}
