//! The strict parse, the retry and the off switch, with a fake brain: no call reaches qwen4.

use std::sync::Mutex;

use super::*;
use crate::placement_service::journal::{Learned, StartSeen};

fn cands() -> Vec<Candidate> {
    vec![
        Candidate {
            door: "darwin-fork".into(),
            host: Some("lab1x1".into()),
        },
        Candidate {
            door: "darwin-fork".into(),
            host: None,
        },
    ]
}

#[test]
fn only_one_line_naming_a_listed_pair_is_a_pick() {
    let c = cands();
    assert_eq!(parse("darwin-fork lab1x1", &c, "lab2x1"), Ok(c[0].clone()));
    assert_eq!(
        parse(" `darwin-fork LAB2X1` \n", &c, "lab2x1"),
        Ok(c[1].clone())
    );
    assert_eq!(parse("NONE", &c, "lab2x1"), Err(Refused::None));
    for off in [
        "darwin-fork lab1x2",
        "mia lab1x1",
        "darwin-fork",
        "darwin-fork lab1x1 because it is idle",
        "darwin-fork lab1x1\ndarwin-fork lab2x1",
        "",
    ] {
        assert!(
            matches!(parse(off, &c, "lab2x1"), Err(Refused::OffList(_))),
            "{off:?} is not a pick"
        );
    }
}

struct Fake {
    answers: Mutex<Vec<Result<String, Asked>>>,
    asked: Mutex<Vec<String>>,
}

impl Brain for Fake {
    fn ask(&self, system: &str, user: &str) -> Result<String, Asked> {
        assert_eq!(system, SYSTEM);
        self.asked.lock().unwrap().push(user.to_string());
        self.answers.lock().unwrap().remove(0)
    }
}

fn fake(answers: Vec<Result<String, Asked>>) -> Fake {
    Fake {
        answers: Mutex::new(answers),
        asked: Mutex::new(Vec::new()),
    }
}

#[test]
fn a_timeout_is_asked_once_more_and_a_second_failure_is_unavailable() {
    let f = fake(vec![Err(Asked::Timeout), Ok("darwin-fork lab1x1".into())]);
    assert_eq!(ask(&f, "u"), Ok("darwin-fork lab1x1".into()));
    let f = fake(vec![Err(Asked::Timeout), Err(Asked::Timeout)]);
    assert_eq!(ask(&f, "u"), Err("qwen4_unavailable".into()));
    assert_eq!(f.asked.lock().unwrap().len(), 2);
    let f = fake(vec![Err(Asked::Failed("http 503".into()))]);
    assert_eq!(ask(&f, "u"), Err("qwen4_unavailable".into()));
    assert_eq!(
        f.asked.lock().unwrap().len(),
        1,
        "only a timeout is retried"
    );
}

fn seen(key: &str, ts: u64, ended: &str, ladder: bool) -> StartSeen {
    StartSeen {
        ts_ms: ts,
        key: key.into(),
        need: "build".into(),
        door: "darwin-fork".into(),
        host: "lab1x2".into(),
        decided_by: "qwen4".into(),
        ladder: ladder.then(|| ("darwin-fork".into(), "lab1x1".into())),
        ended: Some(ended.into()),
    }
}

#[test]
fn two_worse_disagreements_in_a_row_turn_qwen4_off_for_the_class_until_rearmed() {
    let mut g = Gate::default();
    let mut l = Learned {
        starts: vec![
            seen("a", 1, "wall", true),
            seen("b", 2, "ok", true),
            seen("c", 3, "failed", true),
            seen("d", 4, "wall", false),
        ],
        ..Learned::default()
    };
    assert!(
        g.score(&l).is_empty(),
        "an ok between resets; an agreeing pick is not scored"
    );
    assert!(!g.is_off("build"));
    l.starts.push(seen("e", 5, "stalled", true));
    let said = g.score(&l);
    assert_eq!(said.len(), 1, "{said:?}");
    assert!(said[0].contains("qwen4 off for `build`"), "{}", said[0]);
    assert!(g.is_off("build"));
    assert!(g.score(&l).is_empty(), "said once, scored once");
    assert!(g.rearm("build"));
    assert!(!g.is_off("build"));
    assert!(!g.rearm("build"));
}
