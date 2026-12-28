//! A door whose box is gone without closing its connections: no reset ever arrives, so the
//! silence is asked about, and a door that no longer answers is given up long before its deadline.

use std::io::{Read as _, Write as _};
use std::net::TcpListener;
use std::sync::Arc;
use std::time::{Duration, Instant};

use letibot_backend::{BackendError, MessagesBackend as _, StreamFlow, TurnRequest};
use letibot_provider::openai::OpenAiProvider;
use letibot_provider::{Credentials, presets};
use letibot_transcript::{TranscriptItem, UserPart};

/// Takes a round, says `said` after `late`, and nothing more. `gone` closes the port and leaves the
/// connection open; otherwise `/health` is answered the whole time.
fn door(said: &'static str, late: Duration, gone: bool) -> String {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/v1/chat/completions", l.local_addr().unwrap());
    std::thread::spawn(move || {
        loop {
            let Ok((mut s, _)) = l.accept() else { continue };
            let mut buf = [0u8; 65536];
            let n = s.read(&mut buf).unwrap_or(0);
            if buf[..n].starts_with(b"GET ") {
                let _ = write!(
                    s,
                    "HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                );
                continue;
            }
            std::thread::spawn(move || {
                std::thread::sleep(late);
                let _ = s.write_all(said.as_bytes());
                let _ = s.flush();
                if said != WHOLE {
                    std::thread::sleep(Duration::from_secs(120));
                }
            });
            if gone {
                break;
            }
        }
    });
    url
}

fn round(url: &str) -> (Result<String, BackendError>, Duration) {
    let p = OpenAiProvider::new(
        &presets::DEEPSEEK,
        Some("deepseek-chat"),
        Credentials {
            key: "sk-test".into(),
            from: "test".into(),
            prices: Default::default(),
            url: Some(url.into()),
        },
    )
    .with_catalogue(Arc::new(letibot_provider::catalogue::Catalogue::default()))
    .with_self_hosted(true)
    .with_first_byte(Duration::from_secs(8))
    .with_stream_silence(Duration::from_secs(8))
    .with_response_timeout(Duration::from_secs(60));
    let items = [TranscriptItem::User {
        speaker: Default::default(),
        parts: vec![UserPart::Text { text: "hi".into() }],
    }];
    let req = TurnRequest {
        system: "",
        tools_json: &[],
        items: &items,
        tail: &[],
        max_output_tokens: Some(64),
        thinking: None,
        json: false,
    };
    let began = Instant::now();
    let out = p.complete(&req, &mut |_| StreamFlow::Continue);
    (out.map(|c| c.text), began.elapsed())
}

const HALF: &str = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\n\
                    data: {\"choices\":[{\"delta\":{\"content\":\"half\"}}]}\n\n";

const WHOLE: &str = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\n\
                     data: {\"choices\":[{\"delta\":{\"content\":\"whole\"}}]}\n\n\
                     data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n\
                     data: [DONE]\n\n";

fn is_lost(e: &BackendError) -> bool {
    matches!(e, BackendError::Unreachable { kind: Some(k), .. }
        if letibot_provider::queue_position::is_lost(*k))
}

#[test]
fn a_door_that_vanished_is_given_up_before_and_after_its_first_byte() {
    for said in ["", HALF] {
        let (out, took) = round(&door(said, Duration::ZERO, true));
        let e = out.expect_err("no answer came");
        assert!(is_lost(&e), "{said:?}: {e}");
        assert!(took < Duration::from_secs(7), "{said:?}: {took:?}");
    }
}

/// A server that is up is waited for: silence alone cuts neither a prefill nor an answer short.
#[test]
fn a_quiet_door_that_answers_its_health_keeps_its_own_deadline() {
    let (out, _) = round(&door(WHOLE, Duration::from_secs(7), false));
    assert_eq!(out.expect("the slow prefill answers"), "whole");
    let (out, took) = round(&door(HALF, Duration::ZERO, false));
    let e = out.expect_err("the stream stopped");
    assert!(!is_lost(&e), "{e}");
    assert!(took >= Duration::from_secs(8), "{took:?}");
}
