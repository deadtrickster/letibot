use std::sync::{Arc, Mutex};

use letibot_tools::builtins::external::web::{
    SafeSearch, SearchError, SearchHit, SearchProvider, SearchQuery, SearchRange, SearchResults,
};
use letibot_tools::testing::external_harness;

struct Capture {
    ranges: Mutex<Vec<SearchRange>>,
    queries: Mutex<Vec<SearchQuery>>,
}

impl SearchProvider for Capture {
    fn search(&self, q: &SearchQuery) -> Result<SearchResults, SearchError> {
        self.search_in(q, &SearchRange::default())
    }

    fn search_in(
        &self,
        q: &SearchQuery,
        range: &SearchRange,
    ) -> Result<SearchResults, SearchError> {
        self.queries.lock().unwrap().push(q.clone());
        self.ranges.lock().unwrap().push(range.clone());
        Ok(SearchResults {
            hits: vec![SearchHit {
                title: "Both Page".into(),
                url: "https://example.com/page".into(),
                snippet: "snippet".into(),
                source: "both".into(),
            }],
            considered: 1,
            provider: "Brave Search + DeepSeek Search".into(),
            rewritten_query: None,
            notes: vec!["one source answered".into()],
        })
    }

    fn describe(&self) -> String {
        "capture".into()
    }
}

#[test]
fn web_search_passes_since_until_and_renders_sources_and_notes() {
    let capture = Arc::new(Capture {
        ranges: Mutex::new(Vec::new()),
        queries: Mutex::new(Vec::new()),
    });
    let mut h = external_harness(letibot_tools::ExternalBackends {
        search: capture.clone(),
        ..letibot_tools::ExternalBackends::unattached()
    });
    let r = h.call(
        "web_search",
        r#"{"query":"rust filetype:pdf","since":"2024-01-01","until":"2024-12-31"}"#,
    );
    assert_eq!(
        r.outcome,
        letibot_transcript::ToolOutcome::Ok,
        "{}",
        r.render()
    );
    let got = capture.ranges.lock().unwrap()[0].clone();
    assert_eq!(got.since.as_deref(), Some("2024-01-01"));
    assert_eq!(got.until.as_deref(), Some("2024-12-31"));
    assert_eq!(
        capture.queries.lock().unwrap()[0].query,
        "rust filetype:pdf"
    );
    assert!(r.payload.contains("source: both"), "{}", r.payload);
    assert!(
        r.notes.join(" ").contains("one source answered"),
        "{:?}",
        r.notes
    );
}

#[test]
fn web_search_passes_safesearch_and_refuses_a_level_it_does_not_know() {
    let capture = Arc::new(Capture {
        ranges: Mutex::new(Vec::new()),
        queries: Mutex::new(Vec::new()),
    });
    let mut h = external_harness(letibot_tools::ExternalBackends {
        search: capture.clone(),
        ..letibot_tools::ExternalBackends::unattached()
    });

    let r = h.call("web_search", r#"{"query":"rust","safesearch":"strict"}"#);
    assert_eq!(
        r.outcome,
        letibot_transcript::ToolOutcome::Ok,
        "{}",
        r.render()
    );
    assert_eq!(
        capture.queries.lock().unwrap()[0].safesearch,
        Some(SafeSearch::Strict)
    );
    assert!(r.render().contains("safesearch strict"), "{}", r.render());

    // Omitted is the current behaviour: each backend's own default.
    let r = h.call("web_search", r#"{"query":"rust"}"#);
    assert_eq!(
        r.outcome,
        letibot_transcript::ToolOutcome::Ok,
        "{}",
        r.render()
    );
    assert_eq!(capture.queries.lock().unwrap()[1].safesearch, None);

    // A level outside the three is refused before anything is sent.
    let r = h.call("web_search", r#"{"query":"rust","safesearch":"always"}"#);
    assert!(
        matches!(r.outcome, letibot_transcript::ToolOutcome::Failed { .. }),
        "{:?}",
        r.outcome
    );
    let said = r.render();
    for want in ["strict", "moderate", "off"] {
        assert!(said.contains(want), "{want} missing: {said}");
    }
    assert_eq!(
        capture.queries.lock().unwrap().len(),
        2,
        "the bad call never reached the provider"
    );
}

#[test]
fn the_description_teaches_the_working_operators_and_freshness_arguments() {
    let h = external_harness(letibot_tools::ExternalBackends::unattached());
    let s =
        h.rt.registry
            .schemas()
            .into_iter()
            .find(|s| s.name == "web_search")
            .expect("web_search");
    for want in [
        "exact phrase",
        "site:host",
        "-term",
        "lang:xx",
        "filetype:ext",
        "intitle:word",
        "inbody:word",
        "AND/OR/NOT",
        "-site:host",
        "after:DATE",
        "before:DATE",
        "since",
        "until",
        "safesearch",
    ] {
        assert!(
            s.description.contains(want),
            "missing {want}: {}",
            s.description
        );
    }
    assert!(s.description.len() < 800, "{} bytes", s.description.len());
    assert_eq!(letibot_tools::lint_description(&s.description), vec![]);
}
