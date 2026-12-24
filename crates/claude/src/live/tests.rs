use super::*;
use serde_json::json;

const ID: &str = "11111111-2222-3333-4444-555555555555";

fn scratch(tag: &str) -> std::path::PathBuf {
    use std::sync::atomic::{AtomicU32, Ordering};
    static N: AtomicU32 = AtomicU32::new(0);
    let p = std::env::temp_dir().join(format!(
        "letibot-claude-live-{tag}-{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&p);
    std::fs::create_dir_all(&p).unwrap();
    p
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
