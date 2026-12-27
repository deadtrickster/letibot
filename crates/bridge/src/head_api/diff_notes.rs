//! A session's branch against its base, and notes on its lines (`docs/diff-notes.md`): two routes
//! under `/v1/sessions/`, the owner's alone like every route there. The reader and the message are
//! `letibot_wire`'s - the same two the TUI's `/branch` pane calls - so a chat and a terminal send
//! the model the same bytes.

use std::net::TcpStream;
use std::path::Path;

use letibot_sessionlog::protocol::{PromptDelivery, ServerFrame};
use letibot_wire::branch::{self, ReadError};
use letibot_wire::contract::Described;
use letibot_wire::diffnotes::{self, Bad, Batch, NoteError};

use super::{
    Active, Server, VERB_PATIENCE, Waited, api_error, attach_live, head_identity, openai_error,
    openai_error_code, reply, target, wait_frame,
};
use serde_json::json;

/// `GET /v1/sessions/{model}/diff`: the branch against its base, within `letibot_wire::branch`'s
/// limits. The repository is read, not the daemon, so a session the store holds and no daemon
/// answers for still answers.
pub(super) fn diff_route(stream: &mut TcpStream, server: &Server, model: &str) {
    let t = match target(server, model) {
        Ok(t) => t,
        Err((status, why)) => return openai_error(stream, status, &why),
    };
    match branch::read(Path::new(&t.workspace)) {
        Ok(diff) => reply::json(stream, 200, None, &diff.to_value()),
        Err(why) => api_error(stream, status_of(&why), code_of(&why), &why.sentence()),
    }
}

/// `POST /v1/sessions/{model}/diff/notes` with `{"notes":[{file,line,side?,text}],"head"?}`: the
/// batch delivered to the session as ONE prompt, and the answer once the daemon has taken it.
/// Everything decidable from the body is decided before the session is reached, so a refusal costs
/// no attach; the head the notes were read at must still be `HEAD`, or nothing is sent.
pub(super) fn notes_route(
    stream: &mut TcpStream,
    server: &Server,
    label: &str,
    model: &str,
    body: &[u8],
) {
    let batch: Batch = match serde_json::from_slice(body) {
        Ok(b) => b,
        Err(e) => {
            return openai_error(
                stream,
                400,
                &format!("the body does not read as a batch of notes: {e}"),
            );
        }
    };
    if let Err(bad) = diffnotes::check(&batch.notes) {
        return api_error(stream, 400, code_of_bad(&bad), &bad.sentence());
    }
    let t = match target(server, model) {
        Ok(t) => t,
        Err((status, why)) => return openai_error(stream, status, &why),
    };
    let workspace = Path::new(&t.workspace);
    let diff = match branch::read(workspace) {
        Ok(diff) => diff,
        Err(why) => return api_error(stream, status_of(&why), code_of(&why), &why.sentence()),
    };
    if let Some(read_at) = batch.head.as_deref()
        && read_at != diff.head
    {
        return api_error(
            stream,
            409,
            "head_moved",
            &NoteError::HeadMoved {
                from: read_at.to_string(),
                to: diff.head.clone(),
            }
            .sentence(),
        );
    }
    let text = match diffnotes::message(workspace, &diff, &batch.notes) {
        Ok(text) => text,
        Err(why) => {
            return api_error(
                stream,
                status_of_note(&why),
                code_of_note(&why),
                &why.sentence(),
            );
        }
    };
    let Some(socket) = t.socket else {
        return api_error(
            stream,
            409,
            "session_stopped",
            &format!(
                "`{model}` is stopped: its daemon is not running. Wake it with `POST \
                 /v1/sessions/{}/wake` and send the batch again. Nothing was sent.",
                t.session_id
            ),
        );
    };
    // The turn this starts is this chat's: a card it raises is notified to the label that asked.
    server.remember_request(&t.session_id, label, model);
    let identity = head_identity(label);
    let mut live = match attach_live(&socket, &t.session_id, &identity) {
        Ok(l) => l,
        Err(why) => return openai_error(stream, 502, &why),
    };
    // A daemon older than `CHAT_HEAD_SINCE` would file the person's words as a peer's (`chat_route`).
    if live.proto < letibot_sessionlog::CHAT_HEAD_SINCE {
        live.detach();
        return openai_error_code(
            stream,
            502,
            "chat_head_unsupported",
            &format!(
                "that session's daemon speaks protocol {}, which does not know a chat head: it \
                 would file the notes as `{identity}`'s instead of as yours. Restart that daemon \
                 from the installed build and send them again. Nothing was sent.",
                live.proto
            ),
        );
    }
    // Until the daemon has taken the prompt, this request is the one attached to the session.
    server.begin_request(&t.session_id);
    let _active = Active {
        server,
        session: t.session_id.clone(),
    };
    let sent =
        match live
            .client
            .prompt_delivered(0, &text, Vec::new(), None, None, PromptDelivery::Queue)
        {
            Ok(id) => id,
            Err(e) => {
                live.detach();
                return openai_error(stream, 502, &format!("could not send the notes: {e}"));
            }
        };
    let taken = wait_frame(&mut live, VERB_PATIENCE, |f| match f {
        ServerFrame::Accepted {
            client_request_id, ..
        }
        | ServerFrame::Rejected {
            client_request_id, ..
        } => *client_request_id == sent,
        _ => false,
    });
    live.detach();
    match taken {
        Waited::Frame(frame) => match *frame {
            ServerFrame::Accepted { note, .. } => reply::json(
                stream,
                200,
                None,
                &json!({
                    "sent": true,
                    "notes": batch.notes.len(),
                    "head": diff.head,
                    "note": note,
                    "text": text,
                }),
            ),
            ServerFrame::Rejected { reason, .. } => {
                api_error(stream, 409, "notes_refused", &reason)
            }
            other => openai_error(
                stream,
                502,
                &format!("the daemon answered {other:?}, not a verdict on the notes"),
            ),
        },
        Waited::Byed(why) => openai_error(
            stream,
            502,
            &format!(
                "the daemon closed the connection before it answered ({why}); the batch was sent \
                 once and may still be queued"
            ),
        ),
        Waited::TimedOut => openai_error(
            stream,
            502,
            &format!(
                "the daemon did not answer within {VERB_PATIENCE:?}; the batch was sent once and \
                 may still be queued"
            ),
        ),
    }
}

/// The status a reading failure answers with: nothing to diff is the caller's fact, git failing is
/// the server's.
fn status_of(why: &ReadError) -> u16 {
    match why {
        ReadError::Git { .. } => 500,
        ReadError::NotARespository | ReadError::NoBase | ReadError::NoMergeBase { .. } => 409,
    }
}

fn code_of(why: &ReadError) -> &'static str {
    match why {
        ReadError::NotARespository => "not_a_repository",
        ReadError::NoBase => "no_base",
        ReadError::NoMergeBase { .. } => "no_merge_base",
        ReadError::Git { .. } => "git_failed",
    }
}

/// An empty batch and an over-large one are refused by their own names: they are not a bad note.
fn code_of_bad(bad: &Bad) -> &'static str {
    match bad {
        Bad::Count(0) => "no_notes",
        Bad::Count(_) => "too_many_notes",
        Bad::Path { .. } | Bad::Line { .. } | Bad::Text { .. } => "bad_note",
    }
}

fn status_of_note(why: &NoteError) -> u16 {
    match why {
        NoteError::Read(_) => 500,
        NoteError::Bad(_) => 400,
        NoteError::HeadMoved { .. } | NoteError::NoLine { .. } => 409,
    }
}

fn code_of_note(why: &NoteError) -> &'static str {
    match why {
        NoteError::Read(_) => "git_failed",
        NoteError::Bad(bad) => code_of_bad(bad),
        NoteError::HeadMoved { .. } => "head_moved",
        NoteError::NoLine { .. } => "no_line",
    }
}
