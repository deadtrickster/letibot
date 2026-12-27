use super::*;
use crate::ErrorKind;

fn input(history: Vec<Event>) -> RunInput {
    RunInput {
        v: V,
        run: "wf-t-1".into(),
        workflow: "t".into(),
        args: vec!["x".into()],
        history,
    }
}

/// The history event that answers `argv` under `key`.
fn event(key: &str, argv: &[&str], stdout: &str) -> Event {
    Event {
        key: key.into(),
        digest: Step::Command(Command::new(argv.iter().copied()).0).digest(),
        at_ms: 1,
        outcome: Outcome::Command(CommandResult {
            stdout: stdout.into(),
            ..CommandResult::default()
        }),
    }
}

/// The open steps as `(key, after)`.
fn open(out: RunOutput) -> Vec<(String, Vec<String>)> {
    match out {
        RunOutput::Pending { steps } => steps.into_iter().map(|s| (s.key, s.after)).collect(),
        other => panic!("not pending: {other:?}"),
    }
}

fn pair(key: &str, after: &[&str]) -> (String, Vec<String>) {
    (key.into(), after.iter().map(|a| a.to_string()).collect())
}

/// One step, then two branches side by side (one of them two steps long), then one after both.
async fn diamond(ctx: Ctx, _: Vec<String>) -> Result<String, Error> {
    ctx.run("top", Command::new(["top"])).await?.ok()?;
    let branch = |name: &'static str, long: bool| {
        let ctx = ctx.clone();
        async move {
            let first = ctx.run(name, Command::new([name])).await?.text()?;
            if long {
                return ctx
                    .run(format!("{name} more"), Command::new([name, first.as_str()]))
                    .await?
                    .text();
            }
            Ok(first)
        }
    };
    let both = ctx
        .all([branch("left", true), branch("right", false)])
        .await;
    let both: Vec<String> = both.into_iter().collect::<Result<_, Error>>()?;
    ctx.run("bottom", Command::new(["bottom", both.join("+").as_str()]))
        .await?
        .text()
}

#[test]
fn a_workflow_stops_at_the_first_step_with_no_outcome() {
    assert_eq!(open(drive(&input(vec![]), diamond)), vec![pair("top", &[])]);
}

#[test]
fn a_join_asks_for_its_branches_together_and_each_keeps_its_own_edges() {
    let mut h = vec![event("top", &["top"], "")];
    assert_eq!(
        open(drive(&input(h.clone()), diamond)),
        vec![pair("left", &["top"]), pair("right", &["top"])]
    );
    // The right branch ends first, and the left one's next step still comes after `left` alone.
    h.push(event("right", &["right"], "r"));
    h.push(event("left", &["left"], "l"));
    assert_eq!(
        open(drive(&input(h.clone()), diamond)),
        vec![pair("left more", &["left"])]
    );
    h.push(event("left more", &["left", "l"], "L"));
    assert_eq!(
        open(drive(&input(h.clone()), diamond)),
        vec![pair("bottom", &["left more", "right"])]
    );
    h.push(event("bottom", &["bottom", "L+r"], "end\n"));
    assert_eq!(
        drive(&input(h), diamond),
        RunOutput::Done {
            result: "end".into()
        }
    );
}

#[test]
fn a_repeated_label_gets_a_counter() {
    async fn twice(ctx: Ctx, _: Vec<String>) -> Result<(), Error> {
        let a = ctx.run("try", Command::new(["a"]));
        let b = ctx.run("try", Command::new(["a"]));
        a.await?;
        b.await?;
        Ok(())
    }
    assert_eq!(
        open(drive(&input(vec![]), twice)),
        vec![pair("try", &[]), pair("try#2", &[])]
    );
}

#[test]
fn a_replay_that_asks_for_something_else_diverges_and_names_the_step() {
    let changed = drive(&input(vec![event("top", &["other"], "")]), diamond);
    let RunOutput::Diverged { why } = changed else {
        panic!("{changed:?}");
    };
    assert!(why.contains("`top`"), "{why}");
    let unasked = drive(&input(vec![event("gone", &["gone"], "")]), diamond);
    let RunOutput::Diverged { why } = unasked else {
        panic!("{unasked:?}");
    };
    assert!(why.contains("`gone`"), "{why}");
}

#[test]
fn an_error_the_workflow_does_not_handle_fails_the_run_by_the_steps_name() {
    let mut refused = event("top", &["top"], "");
    refused.outcome = Outcome::Error(StepError {
        error: ErrorKind::Refused,
        why: "`top` is not in the grant".into(),
    });
    assert_eq!(
        drive(&input(vec![refused]), diamond),
        RunOutput::Failed {
            why: "`top` refused: `top` is not in the grant".into()
        }
    );
    let mut red = event("top", &["top"], "");
    red.outcome = Outcome::Command(CommandResult {
        exit: 3,
        stderr_tail: "no such thing\n".into(),
        ..CommandResult::default()
    });
    assert_eq!(
        drive(&input(vec![red]), diamond),
        RunOutput::Failed {
            why: "`top` exited 3: no such thing".into()
        }
    );
}

#[test]
fn output_the_host_cut_short_is_never_read_as_the_whole() {
    let ran = Ran {
        key: "list".into(),
        result: CommandResult {
            stdout: "[1, 2".into(),
            truncated: true,
            ..CommandResult::default()
        },
    };
    assert!(ran.clone().text().is_err());
    assert!(ran.json::<Vec<u32>>().is_err());
}

#[test]
fn a_step_nobody_waited_for_fails_the_run() {
    async fn careless(ctx: Ctx, _: Vec<String>) -> Result<(), Error> {
        let _dropped = ctx.run("push", Command::new(["push"]));
        Ok(())
    }
    let out = drive(&input(vec![]), careless);
    let RunOutput::Failed { why } = out else {
        panic!("{out:?}");
    };
    assert!(why.contains("`push`"), "{why}");
}

#[test]
fn a_host_of_another_contract_is_refused() {
    let mut other = input(vec![]);
    other.v = V + 1;
    assert!(matches!(drive(&other, diamond), RunOutput::Failed { .. }));
}

/// A request field this build does not know is refused; the same rule holds for a step kind.
#[test]
fn an_unknown_request_does_not_parse() {
    let known = r#"{"kind":"command","argv":["a"],"deadline_s":5}"#;
    assert!(serde_json::from_str::<Step>(known).is_ok());
    let field = r#"{"kind":"command","argv":["a"],"deadline_s":5,"stdin":"x"}"#;
    assert!(serde_json::from_str::<Step>(field).is_err());
    let kind = r#"{"kind":"session","brief":"x"}"#;
    assert!(serde_json::from_str::<Step>(kind).is_err());
}
