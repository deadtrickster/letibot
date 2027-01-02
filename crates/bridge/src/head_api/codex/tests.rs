use super::*;

const ID: &str = "019c1f5e-0f4c-7000-8000-0000000000aa";

fn scratch(tag: &str) -> PathBuf {
    use std::sync::atomic::{AtomicU32, Ordering};
    static N: AtomicU32 = AtomicU32::new(0);
    let p = std::env::temp_dir().join(format!(
        "letibot-cx-view-{tag}-{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&p);
    std::fs::create_dir_all(p.join("sessions/2026/12/26")).unwrap();
    p
}

fn meta() -> String {
    json!({
        "timestamp": "2026-12-26T10:00:00.000Z",
        "type": "session_meta",
        "payload": {
            "session_id": ID,
            "id": ID,
            "timestamp": "2026-12-26T10:00:00.000Z",
            "cwd": "/work/project",
            "originator": "codex_exec",
            "cli_version": "0.180.0",
            "source": "exec",
        }
    })
    .to_string()
}

fn turn() -> String {
    json!({
        "timestamp": "2026-12-26T10:00:00.500Z",
        "type": "turn_context",
        "payload": { "cwd": "/work/project", "model": "gpt-5.3-codex" }
    })
    .to_string()
}

fn user(n: usize) -> String {
    json!({
        "timestamp": format!("2026-12-26T10:{:02}:01.000Z", n % 60),
        "type": "response_item",
        "payload": {
            "type": "message",
            "id": format!("msg_u{n}"),
            "role": "user",
            "content": [{ "type": "input_text", "text": format!("question {n}") }],
            "internal_chat_message_metadata_passthrough": {
                "content_item_kinds": ["user.text"],
                "content_item_metadata": [{ "provenance": { "type": "user" } }],
            },
        }
    })
    .to_string()
}

fn answer(n: usize) -> String {
    json!({
        "timestamp": format!("2026-12-26T10:{:02}:02.000Z", n % 60),
        "type": "response_item",
        "payload": {
            "type": "message",
            "id": format!("msg_a{n}"),
            "role": "assistant",
            "content": [{ "type": "output_text", "text": format!("answer {n}") }],
        }
    })
    .to_string()
}

fn call(n: usize) -> String {
    json!({
        "timestamp": format!("2026-12-26T10:{:02}:03.000Z", n % 60),
        "type": "response_item",
        "payload": {
            "type": "function_call",
            "status": "completed",
            "id": format!("fc_{n}"),
            "name": "exec_command",
            "arguments": json!({ "cmd": "cargo test" }).to_string(),
            "call_id": format!("call_{n}"),
        }
    })
    .to_string()
}

fn result(n: usize) -> String {
    json!({
        "timestamp": format!("2026-12-26T10:{:02}:04.000Z", n % 60),
        "type": "response_item",
        "payload": {
            "type": "function_call_output",
            "id": format!("fco_{n}"),
            "call_id": format!("call_{n}"),
            "output": format!("Process exited with code 0\nOutput:\nok {n}\n"),
        }
    })
    .to_string()
}

fn write(home: &Path, lines: &[String], trailing: &str) -> PathBuf {
    let path = home.join(format!(
        "sessions/2026/12/26/rollout-2026-12-26T10-00-00-{ID}.jsonl"
    ));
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
fn list_names_the_kind_the_box_the_model_mark_and_whether_it_is_live() {
    let home = scratch("list");
    write(&home, &[meta(), turn(), user(1), answer(1)], "");
    let live: HashSet<String> = HashSet::new();
    let rows = list(Some(&home), "box-a", &live).unwrap();
    assert_eq!(rows.len(), 1);
    let row = &rows[0];
    assert_eq!(row["kind"], KIND);
    assert_eq!(row["id"], ID);
    assert_eq!(row["model_id"], format!("cx-{ID}"));
    assert_eq!(row["host"], "box-a");
    assert_eq!(row["title"], "question 1");
    assert_eq!(row["cwd"], "/work/project");
    assert_eq!(row["model"], "gpt-5.3-codex");
    assert_eq!(row["live"], false, "a rollout holds no process here");
    assert!(list(None, "box-a", &live).unwrap().is_empty());
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn pages_walk_back_without_a_gap_or_a_repeat() {
    let home = scratch("pages");
    let mut lines = vec![meta(), turn()];
    for n in 0..40 {
        lines.push(user(n));
        lines.push(answer(n));
    }
    let path = write(&home, &lines, "");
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
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn a_call_row_is_a_fence_with_its_call_and_a_line_being_written_is_not_served() {
    let home = scratch("tool");
    let path = write(
        &home,
        &[meta(), turn(), user(1), call(1), result(1), answer(1)],
        r#"{"timestamp":"2026-12-26T10:00:09.000Z","type":"response_item","payload":{"type":"mess"#,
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
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn a_tail_serves_completed_lines_once_and_keeps_the_call_behind_it() {
    let home = scratch("tail");
    let path = write(&home, &[meta(), turn(), user(1), call(1)], "");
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
    let _ = std::fs::remove_dir_all(&home);
}
