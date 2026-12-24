//! Selection as context on diagram cards (S14): the ids read from mermaid source against the ids
//! letichat reads off mermaid 11's SVG, the ```selection block against `buildSelectionBlock`'s
//! spec strings, the picker keys, re-anchoring onto a newer version, persistence, and the card
//! at every width.

use super::*;
use crate::app::diagram_sel::block::{
    Container, Described, ElementRef, Group, Limits, SelKind, append_selection_block,
    build_selection_block, chip_text, count_kinds, parse_element_path,
};
use crate::app::diagram_sel::mermaid_src::{find_line, highlighted, line_quote, parse};
use std::sync::{Arc, Mutex};

// --- the block: letichat's `selection.spec.ts`, its expected strings copied --------------

fn r(path: &str) -> ElementRef {
    ElementRef {
        ty: "mermaid".into(),
        container: Container::Message {
            message: "m1".into(),
            part: 0,
            block: Some(0),
        },
        version: 1,
        path: path.into(),
        selector: None,
    }
}

fn login_flow() -> Group {
    Group {
        title: "mermaid \"login flow\" (flowchart)".into(),
        name: "login flow".into(),
        version: 1,
        elements: vec![
            Described {
                r: r("node/B"),
                kind: SelKind::Node,
                label: "Check password".into(),
                detail: None,
                excerpt: vec![(3, "A[Login] -->|ok| B{Check password}".into())],
            },
            Described {
                r: r("edge/L_A_B_0"),
                kind: SelKind::Edge,
                label: "ok".into(),
                detail: Some("(A -> B)".into()),
                excerpt: vec![(3, "A[Login] -->|ok| B{Check password}".into())],
            },
        ],
    }
}

#[test]
fn the_block_names_each_element_by_path_and_label_then_the_source_lines_once() {
    assert_eq!(
        build_selection_block(&[login_flow()], Limits::default()),
        [
            "```selection",
            "selected: 1 node, 1 edge in mermaid \"login flow\" (flowchart) v1",
            "- node/B \"Check password\"",
            "- edge/L_A_B_0 \"ok\" (A -> B)",
            "source:",
            "3: A[Login] -->|ok| B{Check password}",
            "```",
        ]
        .join("\n")
    );
}

#[test]
fn the_block_is_empty_when_nothing_is_selected() {
    assert_eq!(build_selection_block(&[], Limits::default()), "");
    let empty = Group {
        elements: Vec::new(),
        ..login_flow()
    };
    assert_eq!(build_selection_block(&[empty], Limits::default()), "");
}

#[test]
fn the_block_stays_under_its_cap_and_counts_what_it_left_out() {
    let many = Group {
        elements: (0..300)
            .map(|i| Described {
                r: r(&format!("node/N{i}")),
                kind: SelKind::Node,
                label: format!("Step number {i} of the long flow"),
                detail: None,
                excerpt: Vec::new(),
            })
            .collect(),
        ..login_flow()
    };
    let b = build_selection_block(std::slice::from_ref(&many), Limits::default());
    assert!(b.len() <= 2400 + 64, "{}", b.len());
    assert!(b.contains(" more not shown)"), "{b}");
    let small = build_selection_block(
        &[many],
        Limits {
            elements_per_group: 5,
            ..Limits::default()
        },
    );
    assert!(small.contains("(295 more not shown)"), "{small}");
}

#[test]
fn backticks_in_a_label_cannot_close_the_block() {
    let tricky = Group {
        elements: vec![Described {
            r: r("node/X"),
            kind: SelKind::Node,
            label: "a ```\nb".into(),
            detail: None,
            excerpt: Vec::new(),
        }],
        ..login_flow()
    };
    let b = build_selection_block(&[tricky], Limits::default());
    assert_eq!(b.matches("```").count(), 2, "{b}");
}

#[test]
fn the_block_rides_after_the_words() {
    let b = build_selection_block(&[login_flow()], Limits::default());
    let sent = append_selection_block("make this red  \n", &b);
    assert!(
        sent.starts_with("make this red\n\n```selection\n"),
        "{sent}"
    );
    assert_eq!(append_selection_block("", &b), b);
    assert_eq!(append_selection_block("words", ""), "words");
}

#[test]
fn chips_count_kinds_in_first_seen_order() {
    use SelKind::*;
    assert_eq!(count_kinds(&[Node, Edge, Node]), "2 nodes, 1 edge");
    assert_eq!(chip_text(&[Node], "login flow"), "1 node - login flow");
    assert_eq!(count_kinds(&[Span, Span]), "2 spans");
}

#[test]
fn element_paths_read_local_kind_and_id() {
    assert_eq!(parse_element_path("node/B"), Some((None, "node", "B")));
    assert_eq!(
        parse_element_path("p1/span/L1-L3"),
        Some((Some("p1"), "span", "L1-L3"))
    );
    assert_eq!(parse_element_path("cell/a/b"), Some((None, "cell", "a/b")));
    assert_eq!(parse_element_path("blob/x"), None);
    assert_eq!(parse_element_path("node"), None);
}

#[test]
fn a_ref_serialises_as_letichats_shape() {
    let v = serde_json::to_value(r("node/B")).unwrap();
    assert_eq!(
        v,
        serde_json::json!({"type":"mermaid","container":{"message":"m1","part":0,"block":0},"version":1,"path":"node/B"})
    );
}

// --- ids from the source: letichat's fixtures, and mermaid 11's numbering ----------------

const FLOWCHART: &str = "flowchart TD\n  A[Login] -->|ok| B{Check}\n  B -->|yes| C[Home]\n  B -.->|no| A\n  subgraph S1 [Auth]\n    C\n  end";
const CLASS: &str = "classDiagram\n  class Animal {\n    +String name\n    +eat()\n  }\n  class Duck\n  Animal <|-- Duck : inherits";
const STATE: &str = "stateDiagram-v2\n  [*] --> Idle\n  Idle --> Running : start\n  Running --> Idle : stop\n  Running --> [*]";
const ER: &str = "erDiagram\n  CUSTOMER ||--o{ ORDER : places\n  ORDER ||--|{ LINE_ITEM : contains";
const SEQUENCE: &str = "sequenceDiagram\n  participant Alice\n  participant Bob as Server\n  Alice->>Bob: Hello\n  Bob-->>Alice: Hi back\n  Note right of Bob: thinks";
const GANTT: &str = "gantt\n  title Plan\n  dateFormat YYYY-MM-DD\n  section Build\n  Design :a1, 2026-01-01, 3d\n  Code   :a2, after a1, 5d";

fn rows(source: &str) -> Vec<(String, SelKind, String, String)> {
    parse(source)
        .elements
        .into_iter()
        .map(|e| {
            (
                e.path,
                e.kind,
                e.label,
                e.connects
                    .map(|(a, b)| format!("{a}->{b}"))
                    .unwrap_or_default(),
            )
        })
        .collect()
}

fn row(p: &str, k: SelKind, l: &str, c: &str) -> (String, SelKind, String, String) {
    (p.into(), k, l.into(), c.into())
}

#[test]
fn flowchart_nodes_the_subgraph_and_edges_with_their_ends_and_labels() {
    use SelKind::*;
    assert_eq!(
        rows(FLOWCHART),
        vec![
            row("node/A", Node, "Login", ""),
            row("node/B", Node, "Check", ""),
            row("node/C", Node, "Home", ""),
            row("node/S1", Node, "Auth", ""),
            row("edge/L_A_B_0", Edge, "ok", "A->B"),
            row("edge/L_B_C_0", Edge, "yes", "B->C"),
            row("edge/L_B_A_0", Edge, "no", "B->A"),
        ]
    );
}

#[test]
fn class_classes_and_the_relation_between_them() {
    let r = rows(CLASS);
    assert_eq!(r[0].0, "node/Animal");
    assert!(r[0].2.contains("Animal"));
    assert_eq!(r[1], row("node/Duck", SelKind::Node, "Duck", ""));
    assert_eq!(
        r[2],
        row(
            "edge/id_Animal_Duck_1",
            SelKind::Edge,
            "inherits",
            "Animal->Duck"
        )
    );
}

#[test]
fn state_states_without_markers_and_transitions_by_index() {
    let r = rows(STATE);
    let nodes: Vec<&str> = r
        .iter()
        .filter(|x| x.1 == SelKind::Node)
        .map(|x| x.0.as_str())
        .collect();
    assert_eq!(nodes, ["node/Idle", "node/Running"]);
    let edges: Vec<(&str, &str)> = r
        .iter()
        .filter(|x| x.1 == SelKind::Edge)
        .map(|x| (x.0.as_str(), x.2.as_str()))
        .collect();
    assert_eq!(
        edges,
        [
            ("edge/edge0", "edge0"),
            ("edge/edge1", "start"),
            ("edge/edge2", "stop"),
            ("edge/edge3", "edge3"),
        ]
    );
}

#[test]
fn er_entities_and_relationships_with_both_ends() {
    use SelKind::*;
    assert_eq!(
        rows(ER),
        vec![
            row("node/CUSTOMER", Node, "CUSTOMER", ""),
            row("node/ORDER", Node, "ORDER", ""),
            row("node/LINE_ITEM", Node, "LINE_ITEM", ""),
            row(
                "edge/id_entity-CUSTOMER-0_entity-ORDER-1_0",
                Edge,
                "places",
                "CUSTOMER->ORDER"
            ),
            row(
                "edge/id_entity-ORDER-1_entity-LINE_ITEM-2_1",
                Edge,
                "contains",
                "ORDER->LINE_ITEM"
            ),
        ]
    );
}

#[test]
fn sequence_participants_messages_and_notes() {
    use SelKind::*;
    let r = rows(SEQUENCE);
    for want in [
        row("node/Alice", Node, "Alice", ""),
        row("node/Bob", Node, "Server", ""),
        row("edge/i0", Edge, "Hello", "Alice->Bob"),
        row("edge/i1", Edge, "Hi back", "Bob->Alice"),
        row("label/i2", Label, "thinks", ""),
    ] {
        assert!(r.contains(&want), "{want:?} in {r:?}");
    }
}

#[test]
fn gantt_tasks_by_their_id_and_name() {
    use SelKind::*;
    assert_eq!(
        rows(GANTT),
        vec![
            row("node/a1", Node, "Design", ""),
            row("node/a2", Node, "Code", ""),
        ]
    );
}

#[test]
fn other_types_select_by_source_line() {
    for src in [
        "pie title Pets\n  \"Dogs\" : 386\n  \"Cats\" : 85",
        "mindmap\n  root((Plan))\n    Build\n    Test",
        "journey\n  title Day\n  section Work\n    Code: 5: Me",
        "gitGraph\n  commit\n  branch dev\n  commit",
        "timeline\n  title T\n  2026 : Start\n  2027 : End",
    ] {
        let r = rows(src);
        assert!(!r.is_empty(), "{src}");
        assert!(
            r.iter()
                .all(|x| x.0.starts_with("line/") && x.1 == SelKind::Span),
            "{src}: {r:?}"
        );
    }
}

/// Read off mermaid 11 renders: a repeated pair counts from 2, a chain and `&` expand in order,
/// an edge's own id wins, a dash inside an id is the id's.
#[test]
fn flowchart_edge_counters_follow_mermaid() {
    let src = "flowchart TD\n  A[Login] --> B\n  A --> B\n  A -.-> B\n  B --> C & D\n  C --> D --> E\n  X e1@--> Y\n  n_1-x[Dash] --> n_1\n  A -- text --> C\n  A ==> F\n  A --o G --x H\n  subgraph outer [Outer]\n    P\n  end\n  outer --> A";
    let edges: Vec<String> = parse(src)
        .elements
        .into_iter()
        .filter(|e| e.kind == SelKind::Edge)
        .map(|e| e.path)
        .collect();
    assert_eq!(
        edges,
        [
            "edge/L_A_B_0",
            "edge/L_A_B_2",
            "edge/L_A_B_3",
            "edge/L_B_C_0",
            "edge/L_B_D_0",
            "edge/L_C_D_0",
            "edge/L_D_E_0",
            "edge/e1",
            "edge/L_n_1-x_n_1_0",
            "edge/L_A_C_0",
            "edge/L_A_F_0",
            "edge/L_A_G_0",
            "edge/L_G_H_0",
            "edge/L_outer_A_0",
        ]
    );
    let nodes: Vec<String> = parse(src)
        .elements
        .into_iter()
        .filter(|e| e.kind == SelKind::Node)
        .map(|e| e.path)
        .collect();
    assert!(nodes.contains(&"node/n_1-x".to_string()), "{nodes:?}");
    assert_eq!(nodes.last().map(String::as_str), Some("node/outer"));
}

#[test]
fn sequence_statement_indices_follow_mermaid() {
    let src = "sequenceDiagram\n  autonumber\n  box Aqua Group\n  participant A\n  end\n  A->>+B: one\n  B-->>-A: two\n  alt ok\n    A->>B: three\n  else bad\n    A->>B: four\n  end\n  opt maybe\n    A->>B: five\n  end\n  par p1\n    A->>B: six\n  and p2\n    A->>C: seven\n  end\n  rect rgb(0,0,0)\n    A->>B: eight\n  end\n  critical c\n    A->>B: nine\n  option o\n    A->>B: ten\n  end\n  break b\n    A->>B: eleven\n  end\n  activate B\n  deactivate B\n  A->>B: twelve";
    let ids: Vec<String> = parse(src)
        .elements
        .into_iter()
        .filter(|e| e.kind == SelKind::Edge)
        .map(|e| e.id)
        .collect();
    assert_eq!(
        ids,
        [
            "i1", "i3", "i6", "i8", "i11", "i14", "i16", "i19", "i22", "i24", "i27", "i31"
        ]
    );
}

#[test]
fn gantt_tasks_without_an_id_count_from_one() {
    let src = "gantt\n  dateFormat YYYY-MM-DD\n  section Build\n  Design :a1, 2026-01-01, 3d\n  Code   :after a1, 5d\n  Ship :crit, done, s1, 2026-01-10, 1d\n  section Test\n  Check :2026-01-12, 2d\n  Milestone : milestone, m1, 2026-01-15, 0d";
    let ids: Vec<String> = parse(src).elements.into_iter().map(|e| e.id).collect();
    assert_eq!(ids, ["a1", "task1", "s1", "task2", "m1"]);
}

#[test]
fn class_and_state_counters_follow_mermaid() {
    let class = "classDiagram\n  Animal <|-- Duck : inherits\n  Animal <|-- Fish\n  Duck --> Pond\n  Animal <|-- Duck";
    let ids: Vec<String> = parse(class)
        .elements
        .into_iter()
        .filter(|e| e.kind == SelKind::Edge)
        .map(|e| e.id)
        .collect();
    assert_eq!(
        ids,
        [
            "id_Animal_Duck_1",
            "id_Animal_Fish_2",
            "id_Duck_Pond_3",
            "id_Animal_Duck_4"
        ]
    );
    let state = "stateDiagram-v2\n  [*] --> Idle\n  Idle --> Running : start\n  state Running {\n    [*] --> Fast\n    Fast --> Slow\n  }\n  Running --> Idle : stop\n  Idle --> LN\n  Running --> [*]";
    let labels: Vec<(String, String)> = parse(state)
        .elements
        .into_iter()
        .filter(|e| e.kind == SelKind::Edge)
        .map(|e| (e.id, e.label))
        .collect();
    assert_eq!(labels[1], ("edge1".to_string(), "start".to_string()));
    assert_eq!(labels[4], ("edge4".to_string(), "stop".to_string()));
    assert_eq!(labels.len(), 7);
}

#[test]
fn the_type_and_title_are_read_from_the_source() {
    let d = parse("---\ntitle: \"login flow\"\n---\nflowchart LR\nA-->B");
    assert_eq!(d.diagram_type, "flowchart");
    assert_eq!(d.heading().1, "mermaid \"login flow\" (flowchart)");
    assert_eq!(
        parse("gantt\n  title Plan\n").title.as_deref(),
        Some("Plan")
    );
    assert_eq!(parse("%% note\nstateDiagram-v2\n").diagram_type, "state");
}

#[test]
fn line_spans_reanchor_by_their_quote() {
    let src = "pie\n  \"Dogs\" : 386\n  \"Cats\" : 85";
    let q = line_quote(src, 3);
    assert_eq!(find_line(src, &q), Some(3));
    assert_eq!(
        find_line("pie\n  title Pets\n  \"Dogs\" : 386\n  \"Cats\" : 85", &q),
        Some(4)
    );
    assert_eq!(find_line("pie\n  \"Dogs\" : 386", &q), None);
    assert_eq!(
        find_line("pie\n  \"Cats\" : 85\n  x\n  \"Cats\" : 85", &q),
        None
    );
}

#[test]
fn highlight_lines_name_the_ticked_elements_by_the_types_styling() {
    let d = parse(FLOWCHART);
    let h = highlighted(FLOWCHART, &d, &["node/B", "edge/L_B_C_0"], Some("node/A")).unwrap();
    assert!(h.starts_with(FLOWCHART), "{h}");
    assert!(
        h.contains("\n  style B stroke:#e8590c,stroke-width:4px"),
        "{h}"
    );
    assert!(h.contains("\n  linkStyle 1 stroke:#e8590c"), "{h}");
    assert!(h.contains("style A stroke:#1c7ed6"), "{h}");
    let s = parse(STATE);
    let h = highlighted(STATE, &s, &["node/Idle"], None).unwrap();
    assert!(h.contains("class Idle lbsel"), "{h}");
    assert!(highlighted(SEQUENCE, &parse(SEQUENCE), &["node/Alice"], None).is_none());
}

#[test]
fn draw_io_cells_are_nodes_edges_and_edge_labels() {
    let (name, cells) = crate::app::drawio::select_cells(DRAWIO).unwrap();
    assert_eq!(name.as_deref(), Some("architecture"));
    let ids: Vec<(&str, bool)> = cells.iter().map(|c| (c.id.as_str(), c.edge)).collect();
    assert_eq!(ids, [("pg", false), ("rd", false), ("e1", true)]);
    assert_eq!(cells[0].label, "Postgres");
    let marks = crate::app::drawio::Marks {
        ticked: vec!["pg".into()],
        cursor: Some("e1".into()),
        numbers: vec![("pg".into(), 1), ("rd".into(), 2), ("e1".into(), 3)],
    };
    let plain = crate::app::drawio::render(DRAWIO, "light", 400).unwrap();
    let marked = crate::app::drawio::render_marked(DRAWIO, "light", 400, &marks).unwrap();
    assert_ne!(plain, marked, "the marks are drawn");
}

const DRAWIO: &str = r#"<mxfile><diagram name="architecture"><mxGraphModel><root><mxCell id="0"/><mxCell id="1" parent="0"/><mxCell id="pg" value="Postgres" style="rounded=1;" vertex="1" parent="1"><mxGeometry x="20" y="20" width="120" height="60" as="geometry"/></mxCell><mxCell id="rd" value="Redis" vertex="1" parent="1"><mxGeometry x="220" y="20" width="120" height="60" as="geometry"/></mxCell><mxCell id="e1" edge="1" parent="1" source="pg" target="rd"><mxGeometry relative="1" as="geometry"/></mxCell></root></mxGraphModel></diagram></mxfile>"#;

// --- the card, the keys and the send ------------------------------------------------------

/// A reply drawn on a kitty terminal with a render service that answers every source, and the
/// sources it was asked for.
fn app_with(text: &str) -> (App, Arc<Mutex<Vec<String>>>) {
    app_with_at(text, letibot_sessionlog::protocol::PROTOCOL_VERSION)
}

/// The same, attached to a daemon speaking `proto`.
fn app_with_at(text: &str, proto: u32) -> (App, Arc<Mutex<Vec<String>>>) {
    let mut a = app();
    a.apply(hello_at(
        "s",
        vec![brief("s", "one", false)],
        Hub::new("s").snapshot(),
        proto,
    ));
    shell_row(
        &mut a,
        1,
        "s.0",
        "assistant",
        TranscriptItem::Assistant {
            text: text.to_string(),
            tool_calls: Vec::new(),
            truncated: false,
        },
    );
    ready(&mut a)
}

fn ready(a: &mut App) -> (App, Arc<Mutex<Vec<String>>>) {
    let mut a = std::mem::replace(a, app());
    a.mermaid.cache_dir = std::env::temp_dir().join(format!(
        "lb-sel-cache-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    a.set_proto(rano::term::Proto::Kitty);
    let _ = a.screen(100, 40);
    a.set_render_config(&leticode_config::RenderKeys {
        mermaid_url: Some("http://127.0.0.1:9/render".to_string()),
        mermaid_token_file: Some("/tmp/letibot-mermaid-test.token".to_string()),
    });
    let asked = Arc::new(Mutex::new(Vec::new()));
    let log = asked.clone();
    a.mermaid.reader = Some(Arc::new(move |req| {
        log.lock().unwrap().push(req.source.clone());
        Ok(letibot_transcript::testing::png(200, 120))
    }));
    settle(&mut a);
    (a, asked)
}

static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn settle(a: &mut App) {
    for _ in 0..400 {
        a.clock(1_000);
        let _ = a.screen(100, 40);
        if !a.mermaid_busy() {
            a.clock(1_000);
            if !a.mermaid_busy() {
                return;
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    panic!("the render never settled");
}

fn plain(screen: &[String]) -> String {
    screen
        .iter()
        .map(|l| seen(l).trim_end().to_string())
        .collect::<Vec<_>>()
        .join("\n")
}

const LOGIN: &str = "Here it is:\n\n```mermaid\n---\ntitle: login flow\n---\nflowchart TD\n  A[Login] -->|ok| B{Check password}\n  B -->|yes| C[Home]\n  B -.->|no| A\n```\n";

fn picker_open(a: &mut App) {
    assert_eq!(a.key(Key::Enter), None);
    assert!(
        a.mermaid.focus.is_some(),
        "the first Enter focuses the card"
    );
    let s = plain(&a.screen(100, 40));
    assert!(s.contains("s select elements · enter open · esc"), "{s}");
    a.key(Key::Char('s'));
    assert!(a.mermaid.view.is_some(), "s opened no picker");
}

fn prompt_text(r: Option<Action>) -> String {
    match r {
        Some(Action::Prompt(p)) => p.text,
        other => panic!("no prompt: {other:?}"),
    }
}

#[test]
fn enter_focuses_s_lists_space_ticks_and_enter_attaches_the_block() {
    let (mut a, asked) = app_with(LOGIN);
    picker_open(&mut a);
    let s = plain(&a.screen(100, 40));
    assert!(s.contains("0 of 6 ticked"), "{s}");
    assert!(s.contains("[ ] node  Check password"), "{s}");
    assert!(s.contains("edge  ok  A -> B"), "{s}");
    // Cursor to 2 (node B), tick it; then the edge A->B by its number.
    a.key(Key::Down);
    a.key(Key::Char(' '));
    a.key(Key::Char('4'));
    a.key(Key::Char(' '));
    let s = plain(&a.screen(100, 40));
    assert!(s.contains("2 of 6 ticked"), "{s}");
    settle(&mut a);
    // The picture was redrawn with the ticked ones outlined.
    let sources = asked.lock().unwrap().clone();
    assert!(
        sources
            .iter()
            .any(|s| s.contains("style B stroke:#e8590c")
                && s.contains("linkStyle 0 stroke:#e8590c")),
        "{sources:#?}"
    );
    a.key(Key::Enter);
    assert!(a.mermaid.focus.is_none());
    let s = plain(&a.screen(100, 40));
    assert!(
        s.contains("◆ attached [1 node, 1 edge - login flow ×] · ⌫ detaches"),
        "{s}"
    );
    typed(&mut a, "make these red");
    let sent = prompt_text(a.key(Key::Enter));
    assert_eq!(
        sent,
        [
            "make these red",
            "",
            "```selection",
            "selected: 1 node, 1 edge in mermaid \"login flow\" (flowchart) v1",
            "- node/B \"Check password\"",
            "- edge/L_A_B_0 \"ok\" (A -> B)",
            "source:",
            "5: A[Login] -->|ok| B{Check password}",
            "6: B -->|yes| C[Home]",
            "7: B -.->|no| A",
            "```",
        ]
        .join("\n")
    );
    // Sent once; the selection stays, not attached.
    let s = plain(&a.screen(100, 40));
    assert!(
        s.contains("◇ selected [1 node, 1 edge - login flow ×]"),
        "{s}"
    );
    assert_eq!(a.diagram_sel.stored.entries.len(), 2);
}

#[test]
fn a_adds_all_x_clears_and_slash_filters() {
    let (mut a, _) = app_with(LOGIN);
    picker_open(&mut a);
    a.key(Key::Char('a'));
    assert_eq!(a.diagram_sel.live().count(), 6);
    a.key(Key::Char('x'));
    assert_eq!(a.diagram_sel.live().count(), 0);
    a.key(Key::Char('/'));
    typed(&mut a, "home");
    let v = a.mermaid.view.clone().unwrap();
    assert_eq!(v.rows.len(), 1, "{v:?}");
    assert_eq!(v.rows[0].path, "node/C");
    a.key(Key::Enter);
    a.key(Key::Char(' '));
    let paths: Vec<String> = a.diagram_sel.live().map(|e| e.r.path.clone()).collect();
    assert_eq!(paths, ["node/C"]);
    // Esc keeps the selection and leaves it unattached.
    a.key(Key::Esc);
    assert!(a.mermaid.focus.is_none());
    assert!(!a.diagram_sel.attached());
    typed(&mut a, "hello");
    assert_eq!(prompt_text(a.key(Key::Enter)), "hello");
}

#[test]
fn backspace_on_an_empty_composer_detaches_then_clears() {
    let (mut a, _) = app_with(LOGIN);
    picker_open(&mut a);
    a.key(Key::Char(' '));
    a.key(Key::Enter);
    assert!(a.diagram_sel.attached());
    a.key(Key::Backspace);
    assert!(!a.diagram_sel.attached());
    assert_eq!(a.diagram_sel.live().count(), 1);
    a.key(Key::Backspace);
    assert_eq!(a.diagram_sel.stored.entries.len(), 0);
    let s = plain(&a.screen(100, 40));
    assert!(!s.contains("selected"), "{s}");
}

#[test]
fn enter_twice_opens_the_viewer() {
    let (mut a, _) = app_with(LOGIN);
    a.key(Key::Enter);
    a.key(Key::Enter);
    assert!(matches!(
        a.diff_popup.as_ref().map(|p| &p.body),
        Some(crate::app::diff_popup::PopupBody::Picture { .. })
    ));
}

fn reply(a: &mut App, seq: u64, id: &str, text: &str) {
    shell_row(
        a,
        seq,
        id,
        "assistant",
        TranscriptItem::Assistant {
            text: text.to_string(),
            tool_calls: Vec::new(),
            truncated: false,
        },
    );
    settle(a);
}

#[test]
fn a_new_version_reanchors_by_id_and_strikes_out_what_is_gone() {
    let (mut a, _) = app_with(LOGIN);
    picker_open(&mut a);
    a.key(Key::Char('a'));
    a.key(Key::Enter);
    // v2 drops Home and its edge, and renames Check password.
    reply(
        &mut a,
        10,
        "s.5",
        "Done:\n\n```mermaid\n---\ntitle: login flow\n---\nflowchart TD\n  A[Login] -->|ok| B{Check}\n  B -.->|no| A\n```\n",
    );
    type Live = (String, u32, Option<(String, usize)>);
    let live: Vec<Live> = a
        .diagram_sel
        .live()
        .map(|e| (e.r.path.clone(), e.r.version, e.r.container.card()))
        .collect();
    assert_eq!(
        live.iter().map(|x| x.0.as_str()).collect::<Vec<_>>(),
        ["node/A", "node/B", "edge/L_A_B_0", "edge/L_B_A_0"]
    );
    assert!(
        live.iter()
            .all(|x| x.1 == 2 && x.2 == Some(("s.5".to_string(), 0)))
    );
    let gone: Vec<&str> = a
        .diagram_sel
        .stored
        .entries
        .iter()
        .filter(|e| e.stale)
        .map(|e| e.r.path.as_str())
        .collect();
    assert_eq!(gone, ["node/C", "edge/L_B_C_0"]);
    let s = plain(&a.screen(120, 40));
    assert!(
        s.contains("[2 nodes, 2 edges - login flow ×]"),
        "the chip counts only live ones:\n{s}"
    );
    assert!(s.contains("gone"), "{s}");
    typed(&mut a, "bigger");
    let sent = prompt_text(a.key(Key::Enter));
    assert!(
        sent.contains("in mermaid \"login flow\" (flowchart) v2"),
        "{sent}"
    );
    assert!(
        !sent.contains("node/C") && !sent.contains("L_B_C_0"),
        "{sent}"
    );
    assert!(sent.contains("- node/B \"Check\""), "{sent}");
}

#[test]
fn an_untitled_diagram_of_another_shape_is_not_a_new_version() {
    let (mut a, _) = app_with("```mermaid\nflowchart TD\n  A --> B\n```\n");
    picker_open(&mut a);
    a.key(Key::Char('a'));
    a.key(Key::Enter);
    reply(
        &mut a,
        10,
        "s.5",
        "```mermaid\nflowchart TD\n  X --> Y\n```\n",
    );
    assert!(
        a.diagram_sel
            .live()
            .all(|e| e.r.container.card() == Some(("s.0".to_string(), 0)))
    );
    assert!(a.diagram_sel.stored.entries.iter().all(|e| !e.stale));
}

/// A daemon older than shared selections: this head keeps the selection in its own file.
const OLD: u32 = letibot_sessionlog::protocol::SELECTION_SINCE - 1;

#[test]
fn the_selection_persists_per_session() {
    let dir = std::env::temp_dir().join(format!("lb-sel-store-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let (mut a, _) = app_with_at(LOGIN, OLD);
    a.diagram_sel.dir = Some(dir.clone());
    picker_open(&mut a);
    a.key(Key::Char(' '));
    a.key(Key::Enter);
    let file = dir.join("s.json");
    let raw = std::fs::read_to_string(&file).expect("written");
    let v: serde_json::Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(v["v"], 1);
    assert_eq!(v["attached"], true);
    assert_eq!(v["entries"][0]["ref"]["path"], "node/A");
    assert_eq!(
        v["entries"][0]["ref"]["container"],
        serde_json::json!({"message":"s.0","part":0,"block":0})
    );
    // A new head on the same session reads it back.
    let (mut b, _) = app_with_at(LOGIN, OLD);
    b.diagram_sel.dir = Some(dir.clone());
    b.session_id = "other".into();
    b.clock(1_000);
    b.session_id = "s".into();
    b.clock(1_000);
    assert_eq!(b.diagram_sel.live().count(), 1);
    assert!(b.diagram_sel.attached());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_drawio_card_lists_its_cells_and_marks_them_in_the_picture() {
    let (mut a, _) = app_with(&format!("```drawio\n{DRAWIO}\n```\n"));
    picker_open(&mut a);
    let v = a.mermaid.view.clone().unwrap();
    assert_eq!(
        v.rows.iter().map(|r| r.path.as_str()).collect::<Vec<_>>(),
        ["cell/pg", "cell/rd", "cell/e1"]
    );
    let before = a.mermaid.held("s.0", 0).unwrap().ck.clone();
    a.key(Key::Char(' '));
    settle(&mut a);
    let after = a.mermaid.held("s.0", 0).unwrap().ck.clone();
    assert_ne!(before, after, "the card shows the marked render");
    a.key(Key::Enter);
    settle(&mut a);
    let back = a.mermaid.held("s.0", 0).unwrap().ck.clone();
    assert_eq!(
        before, back,
        "closing the picker goes back to the plain picture"
    );
    typed(&mut a, "rename");
    let sent = prompt_text(a.key(Key::Enter));
    assert!(
        sent.ends_with("```selection\nselected: 1 node in drawio \"architecture\" v1\n- cell/pg \"Postgres\"\n```"),
        "{sent}"
    );
}

/// The reflow gate: the picker and the chip line stay inside the pane at every width.
#[test]
fn the_picker_and_the_chips_reflow_at_every_width() {
    for w in [20, 24, 32, 40, 60, 80, 100, 120, 160, 200] {
        let (mut a, _) = app_with(LOGIN);
        let _ = a.screen(w, 60);
        picker_open_at(&mut a, w);
        a.key(Key::Char(' '));
        let screen: Vec<String> = a.screen(w, 60).iter().map(|l| seen(l)).collect();
        let joined = screen.join("\n");
        for l in &screen {
            assert!(
                width::width(l) <= w,
                "{w}: a row past the edge: {l:?}\n{joined}"
            );
        }
        assert!(joined.contains("ticked"), "{w}: no picker\n{joined}");
        a.key(Key::Enter);
        let screen: Vec<String> = a.screen(w, 60).iter().map(|l| seen(l)).collect();
        for l in &screen {
            assert!(width::width(l) <= w, "{w}: {l:?}");
        }
        assert!(
            screen.iter().any(|l| l.contains("◆ attached")),
            "{w}: no chip line\n{}",
            screen.join("\n")
        );
    }
}

fn picker_open_at(a: &mut App, w: usize) {
    a.key(Key::Enter);
    let _ = a.screen(w, 60);
    a.key(Key::Char('s'));
    assert!(a.mermaid.view.is_some(), "{w}: s opened no picker");
}

/// The frames the pane-screenshot look is taken from: written only when asked, in colour.
#[test]
fn frames_for_the_eye() {
    let Some(dir) = std::env::var_os("LETIBOT_SELECTION_FRAMES") else {
        return;
    };
    let dir = std::path::PathBuf::from(dir);
    std::fs::create_dir_all(&dir).unwrap();
    let marks = crate::app::drawio::Marks {
        ticked: vec!["pg".into()],
        cursor: Some("e1".into()),
        numbers: vec![("pg".into(), 1), ("rd".into(), 2), ("e1".into(), 3)],
    };
    std::fs::write(
        dir.join("selection-drawio-marked.png"),
        crate::app::drawio::render_marked(DRAWIO, "dark", 600, &marks).unwrap(),
    )
    .unwrap();
    for (w, h) in [(40, 40), (100, 40), (160, 50)] {
        let mut a = App::new(RenderConfig {
            width: w,
            color: true,
            ..RenderConfig::default()
        });
        a.rooms.next_poll_ms = u64::MAX;
        a.apply(hello(
            "s",
            vec![brief("s", "one", false)],
            Hub::new("s").snapshot(),
        ));
        shell_row(
            &mut a,
            1,
            "s.0",
            "assistant",
            TranscriptItem::Assistant {
                text: LOGIN.to_string(),
                tool_calls: Vec::new(),
                truncated: false,
            },
        );
        let (mut a, _) = ready(&mut a);
        let _ = a.screen(w, h);
        picker_open_at(&mut a, w);
        a.key(Key::Down);
        a.key(Key::Char(' '));
        std::fs::write(
            dir.join(format!("selection-{w}x{h}-picker.ansi")),
            a.screen(w, h).join("\n"),
        )
        .unwrap();
        a.key(Key::Enter);
        std::fs::write(
            dir.join(format!("selection-{w}x{h}-chip.ansi")),
            a.screen(w, h).join("\n"),
        )
        .unwrap();
    }
}

// --- S13: the selection the daemon keeps for every head ------------------------------------

fn shared_frame(rev: u64, selection: Option<&str>, id: Option<&str>, stale: bool) -> ServerFrame {
    ServerFrame::Selection {
        session_id: "s".into(),
        rev,
        selection: selection.map(str::to_string),
        by: "librechat:alice".into(),
        client_request_id: id.map(str::to_string),
        stale,
    }
}

fn writes(a: &mut App) -> Vec<(String, u64, Option<serde_json::Value>)> {
    a.take_actions()
        .into_iter()
        .filter_map(|x| match x {
            Action::SetSelection {
                id,
                base_rev,
                selection,
            } => Some((
                id,
                base_rev,
                selection.map(|s| serde_json::from_str(&s).unwrap()),
            )),
            _ => None,
        })
        .collect()
}

/// The first read, answered empty: the head is the daemon's from then on.
fn shared_app() -> App {
    let (mut a, _) = app_with(LOGIN);
    a.diagram_sel.dir = None;
    a.clock(1_000);
    assert!(
        a.take_actions().contains(&Action::GetSelection),
        "a current daemon is asked for the session's selection"
    );
    a.apply(shared_frame(0, None, None, false));
    a
}

#[test]
fn a_tick_is_written_to_the_daemon_at_the_rev_last_read() {
    let mut a = shared_app();
    picker_open(&mut a);
    a.key(Key::Char(' '));
    let w = writes(&mut a);
    assert_eq!(w.len(), 1, "{w:?}");
    let (id, base, sel) = &w[0];
    assert_eq!(*base, 0);
    let sel = sel.as_ref().expect("a selection");
    assert_eq!(sel["entries"][0]["ref"]["path"], "node/A");
    assert_eq!(
        sel["entries"][0]["ref"]["container"],
        serde_json::json!({"message":"s.0","part":0,"block":0})
    );
    // A second tick while the first is out waits for its answer, then goes at the new rev.
    a.key(Key::Down);
    a.key(Key::Char(' '));
    assert!(writes(&mut a).is_empty(), "one write out at a time");
    a.apply(shared_frame(1, None, Some(id), false));
    let w = writes(&mut a);
    assert_eq!(w.len(), 1, "{w:?}");
    assert_eq!(w[0].1, 1);
    assert_eq!(
        w[0].2.as_ref().unwrap()["entries"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
}

#[test]
fn another_heads_write_replaces_the_selection_here() {
    let mut a = shared_app();
    let theirs = serde_json::json!({
        "v": 1, "rev": 3, "attached": true,
        "entries": [{"ref": {"type": "mermaid", "container": {"message": "s.0", "part": 0, "block": 0},
                             "version": 1, "path": "node/B"},
                     "kind": "node", "label": "Check password"}],
    })
    .to_string();
    a.apply(shared_frame(3, Some(&theirs), Some("h9-1"), false));
    assert_eq!(a.diagram_sel.stored.rev, 3);
    assert_eq!(a.diagram_sel.live().count(), 1);
    assert!(a.diagram_sel.attached(), "attached in the other head");
    let line = a.selection_line(80).join("\n");
    assert!(line.contains("login flow"), "{line}");
    assert!(writes(&mut a).is_empty(), "a copy read is not written back");
    // An older copy arriving late changes nothing.
    a.apply(shared_frame(2, None, Some("h9-0"), false));
    assert_eq!(a.diagram_sel.live().count(), 1);
}

#[test]
fn a_stale_write_takes_the_daemons_copy() {
    let mut a = shared_app();
    picker_open(&mut a);
    a.key(Key::Char(' '));
    let (id, ..) = writes(&mut a).remove(0);
    a.apply(shared_frame(4, None, Some(&id), true));
    assert_eq!(a.diagram_sel.stored.rev, 4);
    assert_eq!(a.diagram_sel.live().count(), 0, "the daemon's copy wins");
}

#[test]
fn the_file_a_head_kept_becomes_the_daemons_first_selection_once() {
    let dir = std::env::temp_dir().join(format!("lb-sel-migrate-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("s.json");
    std::fs::write(
        &file,
        serde_json::json!({
            "v": 1, "rev": 9, "attached": true,
            "entries": [{"ref": {"type": "mermaid",
                                 "container": {"message": "s.0", "part": 0, "block": 0},
                                 "version": 1, "path": "node/C"},
                         "kind": "node", "label": "Home"}],
        })
        .to_string(),
    )
    .unwrap();
    let (mut a, _) = app_with(LOGIN);
    a.diagram_sel.dir = Some(dir.clone());
    a.session_id = "other".into();
    a.clock(1_000);
    a.session_id = "s".into();
    a.clock(1_000);
    assert_eq!(a.diagram_sel.live().count(), 1, "read from the file");
    assert!(a.take_actions().contains(&Action::GetSelection));
    a.apply(shared_frame(0, None, None, false));
    let w = writes(&mut a);
    assert_eq!(w.len(), 1, "{w:?}");
    assert_eq!(w[0].1, 0);
    assert_eq!(
        w[0].2.as_ref().unwrap()["entries"][0]["ref"]["path"],
        "node/C"
    );
    assert!(!file.exists(), "the file is read once");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_daemon_that_has_one_wins_over_the_file() {
    let dir = std::env::temp_dir().join(format!("lb-sel-wins-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("s.json");
    std::fs::write(
        &file,
        r#"{"v":1,"rev":2,"entries":[{"ref":{"type":"mermaid","container":{"message":"s.0","part":0,"block":0},"version":1,"path":"node/C"},"kind":"node","label":"Home"}]}"#,
    )
    .unwrap();
    let (mut a, _) = app_with(LOGIN);
    a.diagram_sel.dir = Some(dir.clone());
    a.session_id = "other".into();
    a.clock(1_000);
    a.session_id = "s".into();
    a.clock(1_000);
    a.take_actions();
    a.apply(shared_frame(5, None, None, false));
    assert_eq!(a.diagram_sel.live().count(), 0);
    assert_eq!(a.diagram_sel.stored.rev, 5);
    assert!(writes(&mut a).is_empty());
    assert!(!file.exists());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn an_old_daemon_is_never_asked() {
    let (mut a, _) = app_with_at(LOGIN, OLD);
    a.clock(1_000);
    assert!(!a.take_actions().contains(&Action::GetSelection));
}

/// A head seated read-only because its daemon is an older build may send nothing, so it does not
/// ask the daemon for the shared selection either: the read would be refused, and the chord that
/// attaches anyway asks on the next pass.
#[test]
fn a_read_only_attach_does_not_ask_for_the_shared_selection() {
    let (mut a, _) = app_with_at(LOGIN, letibot_sessionlog::protocol::PROTOCOL_VERSION - 1);
    a.clock(1_000);
    assert!(
        a.skew_locked(),
        "a daemon one number behind seats this head read-only"
    );
    assert!(
        !a.take_actions().contains(&Action::GetSelection),
        "nothing is asked of a daemon this head may not speak to"
    );
}
