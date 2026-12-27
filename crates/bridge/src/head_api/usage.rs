//! `GET /v1/usage?since=24h&by=model` (owner-only): the reading `letibot usage` prints - the rows
//! and their total (`docs/metrics.md` 3.3) - from the one reader, `letibot_metrics::usage`, so the
//! shell, the chat and the TUI cannot count a token differently. Additive: a client that does not
//! know the route read a 404 before and still does.

use std::net::TcpStream;

use letibot_metrics::usage::{By, Report, read};
use serde_json::{Value, json};

use super::{Server, api_error, query_param, reply};

/// `GET /v1/usage`. `since` is a span (`2d`, `12h`, `30m`, `all`; default `24h`), `by` one of
/// `model` (default), `folder`, `session`, `day`. The metrics file is the one beside this server's
/// store, where the daemons serving it write; a box that has none answers `404 no_metrics`.
pub(super) fn usage_route(stream: &mut TcpStream, server: &Server, path_and_query: &str) {
    let since_word = query_param(path_and_query, "since").unwrap_or_default();
    let span = if since_word.trim().is_empty() {
        "24h"
    } else {
        &since_word
    };
    let back_ms = match letibot_metrics::stats::parse_since(span) {
        Ok(ms) => ms,
        Err(why) => return api_error(stream, 400, "invalid_query", &why),
    };
    let by_word = query_param(path_and_query, "by").unwrap_or_default();
    let grouping = if by_word.trim().is_empty() {
        "model"
    } else {
        &by_word
    };
    let by = match By::parse(grouping) {
        Ok(by) => by,
        Err(why) => return api_error(stream, 400, "invalid_query", &why),
    };
    let metrics = match crate::store::metrics_beside(&server.store) {
        Ok(p) => p,
        Err(why) => return api_error(stream, 500, "store_unreadable", &why),
    };
    let sessions = crate::store::file_for(&server.store, "session", None)
        .ok()
        .filter(|p| p.is_file());
    let since_ms = letibot_metrics::stats::floor(super::now_ms(), back_ms);
    let report = match read::open(&metrics, sessions.as_deref())
        .and_then(|c| read::read(&c, since_ms, by))
    {
        Ok(r) => r,
        Err(why) => return api_error(stream, 404, "no_metrics", &why),
    };
    reply::json(stream, 200, None, &usage_json(&report, &server.host));
}

/// The body: the report as it is on the wire, with the box beside it.
pub(super) fn usage_json(report: &Report, host: &str) -> Value {
    let mut body = serde_json::to_value(report).expect("a report is plain numbers and strings");
    if let Some(o) = body.as_object_mut() {
        o.insert("box".into(), json!(host));
    }
    body
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_report_is_the_wire_shape_with_the_box_beside_it() {
        let row = letibot_metrics::usage::Row {
            key: "s-1".into(),
            title: Some("fix the build".into()),
            rounds: 2,
            input: 3000,
            cached: 1800,
            output: 60,
            cost_micros_usd: 4000,
            priced_rounds: 2,
        };
        let report = Report {
            by: By::Session,
            since_ms: 10,
            oldest_ms: Some(11),
            rows: vec![row.clone()],
            total: letibot_metrics::usage::Row {
                key: "total".into(),
                title: None,
                ..row
            },
        };
        let v = usage_json(&report, "box1");
        assert_eq!(v["box"], "box1");
        assert_eq!(v["by"], "session");
        assert_eq!(v["since_ms"], 10);
        assert_eq!(v["oldest_ms"], 11);
        assert_eq!(v["rows"][0]["key"], "s-1");
        assert_eq!(v["rows"][0]["title"], "fix the build");
        assert_eq!(v["rows"][0]["input"], 3000);
        assert_eq!(v["rows"][0]["cached"], 1800);
        assert!(
            v["rows"][0].get("re-prefill").is_none(),
            "derived, not carried"
        );
        assert_eq!(v["rows"][0]["cost_micros_usd"], 4000);
        assert_eq!(v["rows"][0]["priced_rounds"], 2);
        assert_eq!(v["total"]["key"], "total");
        assert!(v["total"].get("title").is_none(), "no title is no key");
        let mut keys: Vec<&str> = v.as_object().unwrap().keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            ["box", "by", "oldest_ms", "rows", "since_ms", "total"]
        );
    }
}
