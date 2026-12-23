//! `holds` and `gc_plan`: what an owner holds and what would be reaped, for every agent, served
//! over MCP so a Claude Code seat can see its own leftovers. Same index, discovery walk and
//! verdicts as `letibot holds` and `letibot gc`. Read-only: nothing here removes, stops or writes.
//!
//! Both answers are bounded by ROWS and not by bytes (R397): a busy box's plan is tens of megabytes,
//! and one line that big costs a client its whole connection. `gc_plan` therefore answers counts,
//! the biggest rows, and what it did not send with the argument that lists it - `mcp::MAX_LINE` is
//! the backstop for everything else, not the plan's own bound.

use std::collections::BTreeMap;

use letibot_tokencore::store::HoldingClass;
use letibot_tools::lifecycle::{self, HoldingView, Places, Plan, Verdict};
use serde_json::{Value, json};

use crate::tools::Bridge;

/// How many of the biggest holdings one answer lists unless `limit` asks for another number. Twenty
/// is what a person acts on from the top of a plan, and it keeps the answer a few kilobytes.
pub const DEFAULT_LIMIT: usize = 20;

/// The most one answer lists whatever `limit` says. Bounded by rows on purpose: a serialized plan
/// cut mid-JSON is worth nothing to the seat that asked for it, so the ROWS are what give way.
pub const MOST_ROWS: usize = 500;

/// The most owners one answer names in its own count of what it left out: the rows left out are
/// named by the owners that hold them, and a box with hundreds of owners does not need every one of
/// them spelled to say whose rows they are.
const MOST_OWNERS: usize = 100;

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
            rundir: places.rundir.clone(),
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
/// promise in the answer so a caller never has to assume it. A plan is TENS OF MEGABYTES on a box
/// with thousands of build directories, so what answers is its summary: totals by class, every
/// owner's counts, the biggest `limit` rows, and `left_out` saying how many rows it did not send,
/// whose they are, and the argument that lists the next ones. `class` narrows the OWNERS' holdings;
/// the box's own logs, spills and gate caches are counted as they are, because no owner claims them.
pub fn gc_plan(
    bridge: &Bridge,
    owner: Option<&str>,
    class: Option<&str>,
    limit: Option<u64>,
    offset: Option<u64>,
) -> Result<Value, String> {
    let class = match class {
        Some(word) => Some(HoldingClass::of(word).ok_or_else(|| {
            format!("`class` must be one of compute, work, cache, record; `{word}` is not")
        })?),
        None => None,
    };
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
    // The scope is the plan itself, narrowed: `totals`, `would_reap` and the per-owner counts are
    // then the same functions the CLI prints, answering about the class asked for rather than a
    // second count of it written here.
    if let Some(class) = class {
        plan.owners.retain_mut(|o| {
            o.holds.retain(|h| h.class == class);
            !o.holds.is_empty()
        });
    }
    let limit = match limit {
        Some(n) => usize::try_from(n).unwrap_or(MOST_ROWS).min(MOST_ROWS),
        None => DEFAULT_LIMIT,
    };
    let offset = offset
        .map(|n| usize::try_from(n).unwrap_or(usize::MAX))
        .unwrap_or(0);
    Ok(plan_answer(&plan, owner, class, limit, offset))
}

/// The answer, from a plan already narrowed to the scope asked for: the numbers `letibot gc`
/// prints, the biggest rows with the owner each belongs to, and the rows this answer does not send.
fn plan_answer(
    plan: &Plan,
    owner: Option<&str>,
    class: Option<HoldingClass>,
    limit: usize,
    offset: usize,
) -> Value {
    let mut rows: Vec<(&str, &HoldingView)> = plan
        .owners
        .iter()
        .flat_map(|o| o.holds.iter().map(move |h| (o.id.as_str(), h)))
        .collect();
    // Biggest first, because a plan is acted on from the top of it. A row nobody measured sorts
    // last: `None` is below every number, and the reverse sort would otherwise put it first.
    rows.sort_by(|a, b| {
        b.1.bytes
            .cmp(&a.1.bytes)
            .then_with(|| a.1.handle.cmp(&b.1.handle))
    });
    let shown: Vec<Value> = rows
        .iter()
        .skip(offset)
        .take(limit)
        .map(|(owner, h)| row(owner, h))
        .collect();

    // What the answer does not carry, counted by the two things that find it again.
    let mut by_class: BTreeMap<&'static str, (u64, u64)> = BTreeMap::new();
    let mut by_owner: BTreeMap<&str, (u64, u64)> = BTreeMap::new();
    let mut left = (0u64, 0u64);
    for (i, (owner, h)) in rows.iter().enumerate() {
        if i >= offset && i < offset + shown.len() {
            continue;
        }
        let bytes = h.bytes.unwrap_or(0);
        left = (left.0 + 1, left.1 + bytes);
        let of_class = by_class.entry(h.class.word()).or_default();
        *of_class = (of_class.0 + 1, of_class.1 + bytes);
        let of_owner = by_owner.entry(*owner).or_default();
        *of_owner = (of_owner.0 + 1, of_owner.1 + bytes);
    }
    let mut owners_left: Vec<(&str, u64, u64)> = by_owner
        .iter()
        .map(|(owner, (holdings, bytes))| (*owner, *holdings, *bytes))
        .collect();
    owners_left.sort_by_key(|(_, _, bytes)| std::cmp::Reverse(*bytes));
    let left_out_owners: Vec<Value> = owners_left
        .iter()
        .take(MOST_OWNERS)
        .map(|(owner, holdings, bytes)| {
            json!({ "owner": owner, "holdings": holdings, "bytes": bytes })
        })
        .collect();

    let mut out = plan.summary_json();
    if let Some(t) = &plan.systemd {
        out["systemd"] = json!({
            "units": t.units,
            "limit": letibot_tools::lifecycle::systemd::UNIT_LIMIT,
            "ours_failed": t.ours_failed,
            "other_failed": t.other_failed,
            "line": t.line(),
        });
    } else if let Some(why) = &plan.systemd_why {
        out["systemd_why"] = json!(why);
    }
    // The owners by size, capped: an owner's count is what says whose the rows left out are, and a
    // box with hundreds of them does not need the tail spelled to answer that.
    let mut owners = out["owners"].as_array().cloned().unwrap_or_default();
    owners.sort_by_key(|o| std::cmp::Reverse(o["bytes"].as_u64().unwrap_or(0)));
    if owners.len() > MOST_OWNERS {
        out["owners_more"] = json!(owners.len() - MOST_OWNERS);
        owners.truncate(MOST_OWNERS);
    }
    out["owners"] = Value::Array(owners);

    let next = offset.saturating_add(shown.len());
    out["holds"] = Value::Array(shown);
    out["scope"] = json!({
        "owner": owner,
        "class": class.map(HoldingClass::word),
        "offset": offset,
        "limit": limit,
    });
    let classes: BTreeMap<String, Value> = by_class
        .iter()
        .map(|(word, (holdings, bytes))| {
            (
                word.to_string(),
                json!({ "holdings": holdings, "bytes": bytes }),
            )
        })
        .collect();
    let mut left_out = json!({
        "holdings": left.0,
        "bytes": left.1,
        "classes": classes,
        "owners": left_out_owners,
        "owners_not_named": by_owner.len().saturating_sub(MOST_OWNERS),
    });
    if left.0 > 0 {
        left_out["ask"] = json!(format!(
            "`gc_plan` with `offset: {next}` lists the next {limit}; `owner: <id>` or `class: \
             <word>` narrows what is counted, and `holds` with `full: true` has one owner's rows \
             with their stamps"
        ));
    }
    out["left_out"] = left_out;
    out["read_only"] = json!(true);
    out["acts"] = json!(
        "nothing: G1 is a plan. Reaping compute is G2, work is G3, caches and records are G4"
    );
    out
}

/// One of the biggest holdings, with the owner that holds it: what an answer names instead of the
/// whole plan. The stamp and the resource's own words are `holds`' `full: true`, not this.
fn row(owner: &str, h: &HoldingView) -> Value {
    json!({
        "owner": owner,
        "kind": h.kind,
        "class": h.class.word(),
        "host": h.host,
        "handle": h.handle,
        "state": h.state.word(),
        "bytes": h.bytes,
        "size": h.size(),
        "verdict": h.verdict.word(),
        "verdict_said": h.verdict.said(),
        "reap_at_ms": match &h.verdict {
            Verdict::At(at, _) => Some(*at),
            _ => None,
        },
    })
}

/// The one line `leticode_status` carries for a session: its own `holds:` line, or `None` when the
/// owner was never recorded - a session opened before this build, which is not a failure.
pub fn status_line(bridge: &Bridge, session: &str) -> Option<String> {
    let store_path = store_of(bridge).ok()?;
    if !crate::store::exists(&store_path) {
        return None;
    }
    let store = crate::store::open_read(&store_path, "owner", None).ok()?;
    let places = Places::here();
    let now = letibot_tools::lifecycle::now_ms();
    let view = lifecycle::owner_status(&store, &places, session).ok()??;
    Some(view.holds_line(now))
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

        // The plan's answer is the same facts as a summary, and never the rendered plan beside the
        // JSON: two spellings of one plan on one line is how the line got to 16 MB (R397).
        let plan = gc_plan(&bridge, Some("s-42"), None, None, None).expect("the plan answers");
        assert_eq!(plan["read_only"], true);
        assert!(
            plan["acts"]
                .as_str()
                .unwrap_or_default()
                .starts_with("nothing"),
            "the read-only promise rides the answer: {plan}"
        );
        assert!(plan["plan"].is_null(), "one spelling, not two: {plan}");
        // The row's 4 KiB is the OWNER's, and `totals` counts what is on this box: a row whose
        // resource the walk did not find is `gone`, and a plan does not add up what is not there.
        assert_eq!(plan["owners"][0]["bytes"], 4096);
        assert!(
            plan["totals"].as_object().is_some_and(|t| t.is_empty()),
            "{plan}"
        );
        assert_eq!(plan["owners"][0]["count"], 1);
        assert_eq!(plan["holds"][0]["handle"], "/w/target");
        assert_eq!(plan["holds"][0]["owner"], "s-42");
        assert_eq!(plan["holds"][0]["verdict"], "keep");
        assert_eq!(
            plan["left_out"]["holdings"], 0,
            "one row and the answer lists it: {plan}"
        );
        assert!(
            plan["left_out"]["ask"].is_null(),
            "there is nothing to ask for"
        );
        assert_eq!(plan["scope"]["owner"], "s-42");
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
        let line = out
            .split(|b| *b == b'\n')
            .next()
            .expect("one answer")
            .to_vec();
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
        // The number the row is about, said out loud: `cargo test -- --nocapture` reads it.
        println!(
            "a plan of 20000 rows: {whole} bytes of JSON, answered in {line} bytes (bound {})",
            crate::mcp::MAX_LINE
        );
        assert!(
            line <= crate::mcp::MAX_LINE,
            "{line} bytes on one line, of a plan whose rows alone are {whole} bytes"
        );
        assert!(
            whole > 4 * crate::mcp::MAX_LINE,
            "the plan this answers is {whole} bytes, and the answer is {line}: the test is only\
             worth its name if the plan is past the bound"
        );
        // The TOOL's summary, not the writer's cut of a serialized plan: it parses.
        let answer: Value = serde_json::from_str(&text).unwrap_or_else(|e| {
            panic!("the answer is the plan's own summary, cut by nothing: {e}: {text}")
        });
        let shown = answer["holds"].as_array().map(Vec::len).unwrap_or(0);
        assert_eq!(shown, DEFAULT_LIMIT, "the biggest are listed: {answer}");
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
        assert_eq!(
            answer["left_out"]["owners"][0]["holdings"].as_u64(),
            Some(20_000 - shown as u64)
        );
        assert_eq!(
            answer["left_out"]["owners_not_named"], 0,
            "one owner holds every row, and it is named: {answer}"
        );
        let ask = answer["left_out"]["ask"].as_str().unwrap_or_default();
        assert!(
            ask.contains("offset") && ask.contains(&shown.to_string()),
            "how to ask for the rest: {ask}"
        );
        assert!(
            answer["plan"].is_null(),
            "the JSON or the rendered plan, never both: {answer}"
        );
        // And the biggest rows are the biggest, not the store's first twenty.
        assert_eq!(answer["holds"][0]["bytes"], 20_000 * 1024);

        // The writer's rule is the backstop for a tool with no summary of its own: `holds` in full
        // is the same store, serialized whole, and it arrives cut rather than not at all.
        let (line, text) = asked(&bridge, "holds", json!({ "full": true }));
        assert!(
            line <= crate::mcp::MAX_LINE,
            "{line} bytes of a full holds answer"
        );
        assert!(
            text.contains("[cut:") && text.contains("Ask for less"),
            "the cut says what happened and what to ask: {:.300}",
            text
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
