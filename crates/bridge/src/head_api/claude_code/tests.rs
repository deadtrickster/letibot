use super::*;

const ID: &str = "11111111-2222-3333-4444-555555555555";

fn scratch(tag: &str) -> PathBuf {
    use std::sync::atomic::{AtomicU32, Ordering};
    static N: AtomicU32 = AtomicU32::new(0);
    let p = std::env::temp_dir().join(format!(
        "letibot-cc-view-{tag}-{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&p);
    std::fs::create_dir_all(p.join("proj-a")).unwrap();
    p
}

fn user(n: usize) -> String {
    format!(
        r#"{{"type":"user","uuid":"u{n}","timestamp":"2026-10-07T12:{:02}:00.000Z","cwd":"/work/project","origin":{{"kind":"human"}},"promptSource":"typed","message":{{"role":"user","content":"question {n}"}}}}"#,
        n % 60
    )
}

fn answer(n: usize) -> String {
    format!(
        r#"{{"type":"assistant","uuid":"a{n}","timestamp":"2026-10-07T12:{:02}:01.000Z","message":{{"model":"claude-opus-5-5","role":"assistant","content":[{{"type":"text","text":"answer {n}"}}]}}}}"#,
        n % 60
    )
}

fn call(n: usize) -> String {
    format!(
        r#"{{"type":"assistant","uuid":"c{n}","timestamp":"2026-10-07T12:{:02}:02.000Z","message":{{"model":"claude-opus-5-5","role":"assistant","content":[{{"type":"tool_use","id":"toolu_{n}","name":"Bash","input":{{"command":"cargo test"}}}}]}}}}"#,
        n % 60
    )
}

fn result(n: usize) -> String {
    format!(
        r#"{{"type":"user","uuid":"r{n}","timestamp":"2026-10-07T12:{:02}:03.000Z","message":{{"role":"user","content":[{{"type":"tool_result","tool_use_id":"toolu_{n}","content":"ok {n}","is_error":false}}]}}}}"#,
        n % 60
    )
}

fn write(dir: &Path, lines: &[String], trailing: &str) -> PathBuf {
    let path = dir.join("proj-a").join(format!("{ID}.jsonl"));
    std::fs::write(&path, format!("{}\n{trailing}", lines.join("\n"))).unwrap();
    path
}

fn texts(page: &Value) -> Vec<String> {
    page["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| {
            format!(
                "{}:{}",
                i["role"].as_str().unwrap(),
                i["text"].as_str().unwrap()
            )
        })
        .collect()
}

#[test]
fn list_names_the_kind_the_box_and_whether_it_is_live() {
    let dir = scratch("list");
    write(&dir, &[user(1), answer(1)], "");
    let live: HashSet<String> = [ID.to_string()].into();
    let rows = list(Some(&dir), "box-a", &live).unwrap();
    assert_eq!(rows.len(), 1);
    let row = &rows[0];
    assert_eq!(row["kind"], KIND);
    assert_eq!(row["id"], ID);
    assert_eq!(row["model_id"], format!("cc-{ID}"));
    assert_eq!(row["host"], "box-a");
    assert_eq!(row["title"], "question 1");
    assert_eq!(row["cwd"], "/work/project");
    assert_eq!(row["live"], true);
    assert!(list(None, "box-a", &live).unwrap().is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn pages_walk_back_without_a_gap_or_a_repeat() {
    let dir = scratch("pages");
    let mut lines = Vec::new();
    for n in 0..40 {
        lines.push(user(n));
        lines.push(answer(n));
    }
    let path = write(&dir, &lines, "");
    let len = std::fs::metadata(&path).unwrap().len();

    let mut seen: Vec<String> = Vec::new();
    let mut before = None;
    let mut pages = 0;
    loop {
        let p = page(&path, ID, before, 7).unwrap();
        assert_eq!(p["end"], len);
        assert!(p["items"].as_array().unwrap().len() <= 7);
        let mut t = texts(&p);
        t.extend(seen);
        seen = t;
        pages += 1;
        match p["before"].as_u64() {
            Some(b) => before = Some(b),
            None => break,
        }
    }
    assert!(pages >= 12);
    let want: Vec<String> = (0..40)
        .flat_map(|n| {
            [
                format!("user:question {n}"),
                format!("assistant:answer {n}"),
            ]
        })
        .collect();
    assert_eq!(seen, want);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_tool_row_is_a_fence_with_its_call_and_a_line_being_written_is_not_served() {
    let dir = scratch("tool");
    let path = write(
        &dir,
        &[user(1), call(1), result(1), answer(1)],
        r#"{"type":"assistant","uuid":"half"#,
    );
    let p = page(&path, ID, None, 50).unwrap();
    let items = p["items"].as_array().unwrap();
    let tool = items
        .iter()
        .find(|i| i["role"] == "tool")
        .expect("a tool row");
    let text = tool["text"].as_str().unwrap();
    assert!(text.contains("letibot-tool"), "{text}");
    assert!(text.contains("cargo test"), "{text}");
    let len = std::fs::metadata(&path).unwrap().len();
    assert!(p["end"].as_u64().unwrap() < len);
    assert_eq!(items.last().unwrap()["text"], "answer 1");
    // One turn: every row after the prompt carries the prompt's id.
    let turn = &items[0]["turn_id"];
    assert!(items.iter().all(|i| &i["turn_id"] == turn));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_tail_serves_completed_lines_once_and_keeps_the_call_behind_it() {
    let dir = scratch("tail");
    let path = write(&dir, &[user(1), call(1)], "");
    let mut tail = Tail::open(&path, ID, None).unwrap();
    assert!(tail.poll().unwrap().0.is_empty());

    let mut f = std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap();
    use std::io::Write;
    let r = result(1);
    let (head, rest) = r.split_at(20);
    f.write_all(head.as_bytes()).unwrap();
    assert!(
        tail.poll().unwrap().0.is_empty(),
        "half a line is not served"
    );
    f.write_all(format!("{rest}\n{}\n", answer(1)).as_bytes())
        .unwrap();
    let (items, end) = tail.poll().unwrap();
    assert_eq!(end, std::fs::metadata(&path).unwrap().len());
    assert_eq!(items.len(), 2);
    assert_eq!(items[0]["role"], "tool");
    assert!(items[0]["text"].as_str().unwrap().contains("cargo test"));
    assert_eq!(items[1]["text"], "answer 1");
    assert!(tail.poll().unwrap().0.is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_session_is_live_only_under_a_claude_process() {
    let root = scratch("proc");
    let proc_dir = |pid: u32, comm: &str, ppid: u32, env: &str| {
        let d = root.join(pid.to_string());
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("stat"), format!("{pid} ({comm}) S {ppid} 1 1 0")).unwrap();
        std::fs::write(d.join("environ"), env.replace('\n', "\0")).unwrap();
    };
    std::fs::create_dir_all(root.join("self")).unwrap();
    proc_dir(50, "claude", 1, "HOME=/x\n");
    proc_dir(
        100,
        "letibot mcp",
        50,
        &format!("A=1\nCLAUDE_CODE_SESSION_ID={ID}\n"),
    );
    let orphan = "99999999-0000-0000-0000-000000000000";
    proc_dir(
        200,
        "sleep",
        1,
        &format!("CLAUDE_CODE_SESSION_ID={orphan}\n"),
    );
    proc_dir(300, "bash", 100, "CLAUDE_CODE_SESSION_ID=../etc\n");
    let live = live_in(&root);
    assert!(live.contains(ID));
    assert!(!live.contains(orphan));
    assert_eq!(live.len(), 1);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn scrub_replaces_credentials_and_keeps_the_rest() {
    let key = format!("sk-ant-api03-{}", "a".repeat(40));
    let said = format!("export KEY={key} and ghp_{} done", "B".repeat(36));
    let got = scrub(&said);
    assert_eq!(got, "export KEY=sk-ant-[redacted] and ghp_[redacted] done");
    assert_eq!(scrub("task-list and sk-short"), "task-list and sk-short");
    assert_eq!(
        scrub("Authorization: Bearer abcdefghijklmnopqrstuvwxyz"),
        "Authorization: Bearer [redacted]"
    );
    let block =
        "a\\n-----BEGIN OPENSSH PRIVATE KEY-----\\nAAAA\\n-----END OPENSSH PRIVATE KEY-----\\nb";
    assert_eq!(scrub(block), "a\\n[redacted]\\nb");
    let cert = "-----BEGIN CERTIFICATE-----x-----END CERTIFICATE-----";
    assert_eq!(scrub(cert), cert);
    // A scrubbed JSON string is still JSON.
    let json = serde_json::to_string(&json!({ "t": said })).unwrap();
    assert!(serde_json::from_str::<Value>(&scrub(&json)).is_ok());
}

#[test]
fn the_registry_counts_a_live_process_and_unfinished_background_work() {
    let other = "99999999-0000-0000-0000-000000000000";
    let gone = "88888888-0000-0000-0000-000000000000";
    let bg = "77777777-0000-0000-0000-000000000000";
    let agents = json!([
        {"pid": 10, "kind": "interactive", "sessionId": ID, "status": "busy"},
        {"pid": 11, "kind": "interactive", "sessionId": gone, "status": "idle"},
        {"kind": "background", "sessionId": other, "state": "stopped"},
        {"kind": "background", "sessionId": bg, "state": "running"},
        {"pid": 12, "kind": "interactive", "sessionId": "../x"},
    ]);
    let live = live_from_agents(&agents, |pid| pid == 10 || pid == 12);
    let want: HashSet<String> = [ID.to_string(), bg.to_string()].into();
    assert_eq!(live, want);
    assert!(live_from_agents(&json!({"not": "a list"}), |_| true).is_empty());
}
