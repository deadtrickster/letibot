//! `holds` and `gc_plan`: what an owner holds and what would be reaped, for every agent, served
//! over MCP so a Claude Code seat can see its own leftovers. Same index, discovery walk and
//! verdicts as `letibot holds` and `letibot gc`. Read-only: nothing here removes, stops or writes.

use letibot_tools::lifecycle::{self, Places, Plan};
use serde_json::{Value, json};

use crate::tools::Bridge;

/// The store this bridge reads its folder's owners from: the one a test named, else the store of
/// the daemon serving the working directory - resolved the way every other bridge read does.
pub(crate) fn store_of(bridge: &Bridge) -> Result<std::path::PathBuf, String> {
    if let Some((store, _)) = bridge.names_source() {
        return Ok(store);
    }
    let here = std::env::current_dir().map_err(|e| e.to_string())?;
    Ok(crate::daemon::resolve(&here)?.store)
}

/// The plan for this folder's owners, read from the store and the disk. `only` narrows it to one
/// owner (a session id, or a package's id).
fn plan_of(bridge: &Bridge, only: Option<&str>) -> Result<Plan, String> {
    let store_path = store_of(bridge)?;
    if !crate::store::exists(&store_path) {
        return Err(format!(
            "there is no store at {}: this folder's daemon has not run here, so nothing is recorded \
             to hold anything",
            store_path.display()
        ));
    }
    let store = crate::store::open_read(&store_path, "owner", None)?;
    let places = Places::here();
    let now = letibot_tools::lifecycle::now_ms();
    let mut plan = lifecycle::plan(&store, &places, only, now).map_err(|e| e.to_string())?;
    // The gate build caches: no owner row names one, so the roots come from the box and the
    // folder's own `[queue] gate_cache_root`.
    let repo = std::env::current_dir().ok();
    plan.read_gate_caches(
        &letibot_harnessd::mergequeue::gate_cache::roots_for(repo.as_deref()),
        &letibot_tools::lifecycle::autoarchive::Here {
            host: places.box_id.clone(),
            pid: std::process::id(),
            proc_root: places.proc_root.clone(),
        },
    );
    Ok(plan)
}

/// `holds`: every owner in this folder's store with what it holds. COUNTS by default - a number
/// per class, the bytes, the memory and the one `holds:` line - because the rows themselves are
/// megabytes for an owner of a build folder; `full` is the caller asking for the rows as well.
pub fn holds(bridge: &Bridge, owner: Option<&str>, full: bool) -> Result<Value, String> {
    let plan = plan_of(bridge, owner)?;
    let mut out = if full {
        plan.to_json()
    } else {
        plan.summary_json()
    };
    out["read_only"] = json!(true);
    out["store"] = json!(store_of(bridge)?.display().to_string());
    Ok(out)
}

/// `gc_plan`: what would be reaped and why, and when - the verdicts only, with the read-only
/// promise in the answer so a caller never has to assume it.
pub fn gc_plan(bridge: &Bridge, owner: Option<&str>) -> Result<Value, String> {
    let mut plan = plan_of(bridge, owner)?;
    // The user manager's table, on the same door the CLI's plan uses: the unit count, and
    // which failed units are letibot's. `holds` does not ask, because a model reads that on every
    // turn and a plan is not worth a `systemctl` call there.
    {
        use letibot_tools::lifecycle::UnitManager as _;
        match letibot_tools::lifecycle::Systemd.table() {
            Ok(t) => plan.systemd = Some(t),
            Err(why) => plan.systemd_why = Some(why),
        }
    }
    let mut out = plan.to_json();
    out["plan"] = json!(plan.render());
    out["read_only"] = json!(true);
    out["acts"] = json!(
        "nothing: G1 is a plan. Reaping compute is G2, work is G3, caches and records are G4"
    );
    Ok(out)
}

/// The one line `leticode_status` carries for a session: its own `holds:` line, or `None` when the
/// owner was never recorded - a session opened before this build, which is not a failure.
pub fn status_line(bridge: &Bridge, session: &str) -> Option<String> {
    let plan = plan_of(bridge, Some(session)).ok()?;
    plan.owners.first().map(|o| o.holds_line(plan.now_ms))
}

#[cfg(test)]
mod tests {
    use super::*;
    use letibot_tokencore::store::{OwnerKind, OwnerRow, Store};

    /// A store of its own per test, under a directory that goes when it does.
    struct Fixture(std::path::PathBuf);

    impl Fixture {
        fn new(tag: &str) -> Fixture {
            let p = std::env::temp_dir()
                .join(format!("letibot-bridge-holds-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&p);
            std::fs::create_dir_all(&p).unwrap();
            Fixture(p)
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// Both tools answer for a store holding one live owner, and neither changes it: the file's
    /// bytes are the same after each call.
    #[test]
    fn holds_and_the_plan_answer_what_the_owner_holds_and_change_nothing() {
        let f = Fixture::new("answer");
        let path = f.0.join("shared.db");
        let store = Store::open(&path).expect("a store");
        let owner = OwnerRow::live("s-42", OwnerKind::Package, Some("/w".into()), 1_000);
        store.put_owner(&owner).expect("an owner");
        store
            .put_holding(
                &letibot_tokencore::store::HoldingRow::new(
                    "s-42",
                    "target",
                    letibot_tokencore::store::HoldingClass::Cache,
                    "/w/target",
                    "owner.json",
                    1_000,
                )
                .measured(Some(4096)),
            )
            .expect("a holding");
        drop(store);
        let before = std::fs::read(&path).expect("the file");
        let bridge = Bridge::new().with_names(f.0.clone(), "/w");

        // The answer a model gets by default: counts, and NOT the rows - an owner of a build
        // folder holds thousands of them and the list is megabytes of a turn.
        let answered = holds(&bridge, Some("s-42"), false).expect("holds answers");
        assert_eq!(answered["owners"][0]["owner"], "s-42");
        assert_eq!(answered["owners"][0]["kind"], "package");
        assert_eq!(answered["owners"][0]["count"], 1);
        assert_eq!(answered["owners"][0]["counts"]["cache"], 1);
        assert_eq!(answered["owners"][0]["bytes"], 4096);
        assert!(
            answered["owners"][0]
                .as_object()
                .is_some_and(|o| o.contains_key("count") && !o.contains_key("holds")),
            "the summary carries the counts and no rows: {answered}"
        );
        assert_eq!(answered["full"], false);
        assert_eq!(answered["read_only"], true);
        assert!(
            answered["owners"][0]["holds_line"]
                .as_str()
                .unwrap_or_default()
                .starts_with("holds:"),
            "{answered}"
        );

        // Asked for, the rows themselves are there.
        let full = holds(&bridge, Some("s-42"), true).expect("holds answers in full");
        assert_eq!(full["owners"][0]["holds"][0]["kind"], "target");
        assert_eq!(full["owners"][0]["holds"][0]["bytes"], 4096);

        let plan = gc_plan(&bridge, Some("s-42")).expect("the plan answers");
        assert_eq!(plan["read_only"], true);
        assert!(
            plan["plan"]
                .as_str()
                .unwrap_or_default()
                .contains("this is a plan"),
            "{plan}"
        );
        assert_eq!(
            std::fs::read(&path).expect("the file"),
            before,
            "a read-only tool changed the store"
        );
    }

    /// A store of one owner holding `rows` build caches, each bigger than the last: the shape a
    /// box's `/build` reaches, and the one R397 was measured on.
    fn seed(path: &std::path::Path, rows: u64) {
        let store = Store::open(path).expect("a store");
        store
            .put_owner(&OwnerRow::live(
                "s-huge",
                OwnerKind::Package,
                Some("/w".into()),
                1_000,
            ))
            .expect("an owner");
        for i in 0..rows {
            store
                .put_holding(
                    &letibot_tokencore::store::HoldingRow::new(
                        "s-huge",
                        "target",
                        letibot_tokencore::store::HoldingClass::Cache,
                        format!("/w/target/{i}/devel/build"),
                        "owner.json",
                        1_000,
                    )
                    .measured(Some(1024 * (i + 1))),
                )
                .expect("a holding");
        }
    }

    /// One `tools/call` answered through the real wire: the answer's line, as the client reads it.
    fn asked(bridge: &Bridge, name: &str, args: Value) -> (usize, String) {
        let req = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": { "name": name, "arguments": args },
        });
        let mut out: Vec<u8> = Vec::new();
        crate::mcp::serve(
            std::io::Cursor::new((req.to_string() + "\n").into_bytes()),
            &mut out,
            bridge,
        )
        .expect("serve");
        let line = out.split(|b| *b == b'\n').next().expect("one answer").to_vec();
        assert_eq!(out.len(), line.len() + 1, "one line, one answer");
        let answer: Value = serde_json::from_slice(&line).expect("a JSON answer");
        assert_eq!(answer["id"], 1, "{answer}");
        let text = answer["result"]["content"][0]["text"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        (line.len(), text)
    }

    /// R397: the whole plan is tens of megabytes on a busy box, and a client that is handed one
    /// line that big drops the connection and every call in flight with it. What answers instead
    /// is a summary that says how many rows it left out, which owner and class they are under, and
    /// the argument that lists the next ones.
    #[test]
    fn a_plan_of_twenty_thousand_rows_answers_under_the_bound_and_names_the_rows_it_left_out() {
        let f = Fixture::new("huge");
        let path = f.0.join("shared.db");
        seed(&path, 20_000);
        let bridge = Bridge::new().with_names(f.0.clone(), "/w");
        // What the plan would have been, so the size the bound is measured against is a fact.
        let whole = serde_json::to_vec(&plan_of(&bridge, None).expect("the plan").to_json())
            .expect("json")
            .len();

        let (line, text) = asked(&bridge, "gc_plan", json!({}));
        assert!(
            line <= 1024 * 1024,
            "{line} bytes on one line, of a plan whose rows alone are {whole} bytes"
        );
        // The TOOL's summary, not the writer's cut of a serialized plan: it parses.
        let answer: Value = serde_json::from_str(&text).unwrap_or_else(|e| {
            panic!("the answer is the plan's own summary, cut by nothing: {e}: {text}")
        });
        let shown = answer["holds"].as_array().map(Vec::len).unwrap_or(0);
        assert_eq!(shown, 20, "the biggest are listed: {answer}");
        assert_eq!(
            answer["left_out"]["holdings"].as_u64(),
            Some(20_000 - shown as u64),
            "the rows left out are counted: {answer}"
        );
        assert_eq!(
            answer["left_out"]["classes"]["cache"]["holdings"].as_u64(),
            Some(20_000 - shown as u64),
            "and named by class: {answer}"
        );
        assert_eq!(answer["left_out"]["owners"][0]["owner"], "s-huge");
        let ask = answer["left_out"]["ask"].as_str().unwrap_or_default();
        assert!(
            ask.contains("offset") && ask.contains(&(shown.to_string())),
            "how to ask for the rest: {ask}"
        );
        assert!(
            answer["plan"].is_null(),
            "the JSON or the rendered plan, never both: {answer}"
        );
    }

    /// A folder with no store is a refusal that says why, not an empty list.
    #[test]
    fn no_store_is_said_rather_than_answered_with_nothing() {
        let f = Fixture::new("nostore");
        let bridge = Bridge::new().with_names(f.0.clone(), "/w");
        let e = holds(&bridge, None, false).expect_err("no store");
        assert!(e.contains("no store"), "{e}");
    }
}
