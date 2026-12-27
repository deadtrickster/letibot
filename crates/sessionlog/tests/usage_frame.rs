//! A head's `/usage` ask (protocol 99): answered with `ServerFrame::Usage` on the connection thread,
//! off the worker, through the reader the daemon installed - and a daemon with none says so rather
//! than leaving the head waiting or answering zeros. A pinned worker is exactly when a person asks.

use std::sync::Arc;
use std::time::Duration;

use letibot_metrics::usage::{By, read};
use letibot_sessionlog::Registry;
use letibot_sessionlog::client::HeadClient;
use letibot_sessionlog::hub::Hub;
use letibot_sessionlog::protocol::{Caps, PROTOCOL_VERSION, ServerFrame};
use letibot_sessionlog::registry::UsageReader;
use letibot_sessionlog::server::{serve, serve_registry};
use letibot_sessionlog::wire::FrameReader;

fn temp(tag: &str) -> std::path::PathBuf {
    let n = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let d = letibot_sessionlog::testing::scratch_root()
        .join(format!("letibot-usage-{tag}-{}-{n}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// The reader a daemon installs: the one `letibot_metrics::usage` reader over its file.
fn reader_for(db: std::path::PathBuf) -> UsageReader {
    Arc::new(move |since: &str, by: By| {
        let back = letibot_metrics::stats::parse_since(since)?;
        let c = read::open(&db, None)?;
        let since_ms = letibot_metrics::stats::floor(letibot_metrics::now_ms(), back);
        read::read(&c, since_ms, by)
    })
}

/// The next `Usage` frame, past whatever else the daemon had to say first.
fn answer(reader: &mut FrameReader<std::os::unix::net::UnixStream>) -> ServerFrame {
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        assert!(std::time::Instant::now() < deadline, "no Usage answer came");
        let f: ServerFrame = reader.read().expect("frame");
        if matches!(f, ServerFrame::Usage { .. }) {
            return f;
        }
    }
}

/// The ask carries the span and the grouping, the answer echoes both with the report the reader
/// read: two priced glm rounds summed once, a local round left unpriced, and their total. A second
/// ask with another grouping is answered on its own, so two in flight cannot be mixed up.
#[test]
fn a_usage_ask_is_answered_with_the_report_the_daemons_reader_reads() {
    let dir = temp("report");
    let db = dir.join("metrics.db");
    let mut w = letibot_metrics::store::Writer::new(
        letibot_metrics::store::open(&db).unwrap(),
        letibot_metrics::store::Identity {
            daemon: "test/1/0".into(),
            build: "test".into(),
        },
        letibot_metrics::store::Settings::default(),
    );
    let round = |session: &str, model: &str, n: [u64; 3], cost: Option<u64>| {
        let e = letibot_metrics::Event::new(letibot_metrics::kind::ROUND)
            .session(session)
            .turn("t#1", Some(0))
            .name(model)
            .n1(n[0])
            .n2(n[1])
            .n3(n[2]);
        match cost {
            Some(c) => e.attr("cost_micros_usd", c),
            None => e,
        }
    };
    w.write_batch(&[
        round("s-u", "glm/glm-5", [1000, 900, 50], Some(1500)),
        round("s-u", "glm/glm-5", [2000, 1000, 10], Some(2500)),
        round("s-v", "qwen-3.8-27b", [400, 100, 20], None),
    ])
    .unwrap();
    drop(w);

    let hub = Hub::new("s-u");
    let registry = Registry::of(hub.clone());
    registry.set_usage_reader(reader_for(db));
    let server = serve_registry(registry, dir.join("d.sock")).expect("bind");
    let (mut head, _hello, mut reader) =
        HeadClient::attach(server.path(), "s-u", 0, "tui", "dead", Caps::default())
            .expect("attach");

    assert!(
        head.usage("all", By::Model).unwrap(),
        "sent at this protocol"
    );
    let ServerFrame::Usage {
        since,
        by,
        report,
        why,
    } = answer(&mut reader)
    else {
        unreachable!()
    };
    assert_eq!((since.as_str(), by), ("all", By::Model));
    assert_eq!(why, None);
    let report = report.expect("the reader read the file");
    assert_eq!(report.rows.len(), 2);
    assert_eq!(report.rows[0].key, "glm/glm-5");
    assert_eq!(
        (
            report.rows[0].rounds,
            report.rows[0].input,
            report.rows[0].cached
        ),
        (2, 3000, 1900)
    );
    assert_eq!(report.rows[0].cost_usd(), Some(0.004));
    assert_eq!(report.rows[1].key, "qwen-3.8-27b");
    assert_eq!(
        report.rows[1].cost_usd(),
        None,
        "a local door carries no price"
    );
    assert_eq!(report.total.input, 3400);

    assert!(head.usage("all", By::Session).unwrap());
    let ServerFrame::Usage {
        by, report, why, ..
    } = answer(&mut reader)
    else {
        unreachable!()
    };
    assert_eq!(by, By::Session);
    assert_eq!(why, None);
    let report = report.unwrap();
    assert_eq!(report.rows[0].key, "s-u");
    assert_eq!(report.rows[0].rounds, 2);
    let _ = head.detach();
    server.shutdown();
}

/// A daemon that installed no reader answers with its reason and no report: an empty table would
/// read as a box that spent nothing, and silence would read as a hang. The frame still echoes the
/// ask, and arrives past whatever the daemon was saying.
#[test]
fn a_daemon_with_no_reader_says_so_and_never_answers_zeros() {
    let dir = temp("none");
    let hub = Hub::new("s-n");
    let server = serve(hub, dir.join("d.sock")).expect("bind");
    let (mut head, hello, mut reader) =
        HeadClient::attach(server.path(), "s-n", 0, "tui", "dead", Caps::default())
            .expect("attach");
    assert!(matches!(
        hello,
        ServerFrame::Hello {
            protocol_version: PROTOCOL_VERSION,
            ..
        }
    ));
    assert!(head.usage("24h", By::Folder).unwrap());
    let ServerFrame::Usage {
        since,
        by,
        report,
        why,
    } = answer(&mut reader)
    else {
        unreachable!()
    };
    assert_eq!((since.as_str(), by), ("24h", By::Folder));
    assert_eq!(report, None);
    let why = why.expect("said, not silently empty");
    assert!(why.contains("no metrics file"), "{why}");
    let _ = head.detach();
    server.shutdown();
}
