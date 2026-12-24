//! Mermaid elements read from the source, with the ids letichat reads off the rendered SVG
//! (`client/src/selection/adapters/mermaid.ts`): `node/<source id>`, flowchart edges
//! `edge/L_<a>_<b>_<n>`, class relations `edge/id_<a>_<b>_<n>`, state transitions `edge/edge<n>`,
//! ER relationships `edge/id_entity-<a>-<i>_entity-<b>-<j>_<n>`, sequence messages and notes by
//! statement index `edge/i<n>` / `label/i<n>`, gantt tasks by id. Other diagram types select by
//! source line, `line/<n>`.
//!
//! The numbering rules were read off mermaid 11's renders (the render service the chat uses).

use super::block::SelKind;
use regex::Regex;
use std::collections::HashMap;
use std::sync::OnceLock;

/// One element a person can point at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Elem {
    pub(crate) path: String,
    pub(crate) kind: SelKind,
    /// The source id the element carries, for excerpts and highlight lines.
    pub(crate) id: String,
    pub(crate) label: String,
    pub(crate) connects: Option<(String, String)>,
    /// A flowchart edge's position among the edges: what `linkStyle` names.
    pub(crate) link_index: Option<usize>,
    /// A subgraph, styled like a node.
    pub(crate) cluster: bool,
}

/// One mermaid source, read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Doc {
    pub(crate) diagram_type: String,
    pub(crate) title: Option<String>,
    pub(crate) elements: Vec<Elem>,
}

impl Doc {
    /// `heading`: the chip's name and the block's title.
    pub(crate) fn heading(&self) -> (String, String) {
        let name = self
            .title
            .clone()
            .unwrap_or_else(|| self.diagram_type.clone());
        let title = format!("mermaid \"{name}\" ({})", self.diagram_type);
        (name, title)
    }
}

const STRUCTURED: [&str; 6] = ["flowchart", "class", "state", "er", "sequence", "gantt"];

fn re(cell: &'static OnceLock<Regex>, pat: &str) -> &'static Regex {
    cell.get_or_init(|| Regex::new(pat).expect("a fixed pattern"))
}

/// The source's lines and the index of the first one after any `---` front matter.
fn body_lines(source: &str) -> (Vec<&str>, usize) {
    let lines: Vec<&str> = source.split('\n').collect();
    let mut start = 0;
    if lines.first().map(|l| l.trim()) == Some("---")
        && let Some(end) = lines.iter().skip(1).position(|l| l.trim() == "---")
    {
        start = end + 2;
    }
    (lines, start)
}

/// The diagram type from its header line.
pub(crate) fn diagram_type_of(source: &str) -> String {
    static HEADERS: OnceLock<Vec<(Regex, &'static str)>> = OnceLock::new();
    let headers = HEADERS.get_or_init(|| {
        [
            (r"^(graph|flowchart)\b", "flowchart"),
            (r"^sequenceDiagram\b", "sequence"),
            (r"^classDiagram(-v2)?\b", "class"),
            (r"^stateDiagram(-v2)?\b", "state"),
            (r"^erDiagram\b", "er"),
            (r"^gantt\b", "gantt"),
        ]
        .into_iter()
        .map(|(p, n)| (Regex::new(p).expect("fixed"), n))
        .collect()
    });
    let (lines, start) = body_lines(source);
    for raw in &lines[start..] {
        let line = raw.trim();
        if line.is_empty() || line.starts_with("%%") {
            continue;
        }
        for (r, name) in headers {
            if r.is_match(line) {
                return name.to_string();
            }
        }
        return line.split_whitespace().next().unwrap_or("").to_string();
    }
    "unknown".to_string()
}

/// The diagram's own title, from front matter or a `title` line.
pub(crate) fn diagram_title_of(source: &str) -> Option<String> {
    static FRONT: OnceLock<Regex> = OnceLock::new();
    static FTITLE: OnceLock<Regex> = OnceLock::new();
    static LINE: OnceLock<Regex> = OnceLock::new();
    if let Some(c) = re(&FRONT, r"^---[ \t]*\n((?s:.*?))\n---").captures(source)
        && let Some(t) = re(&FTITLE, r"(?m)^[ \t]*title:[ \t]*(.+)$").captures(&c[1])
    {
        let t = t[1].trim();
        let t = t.strip_prefix(['"', '\'']).unwrap_or(t);
        let t = t.strip_suffix(['"', '\'']).unwrap_or(t);
        return Some(t.to_string());
    }
    re(&LINE, r"(?m)^[ \t]*title[ \t]+(.+)$")
        .captures(source)
        .map(|c| c[1].trim().to_string())
}

/// Quotes, backticks and `<br>` off a label.
fn unquote(text: &str) -> String {
    static BR: OnceLock<Regex> = OnceLock::new();
    let t = text.trim();
    let t = t.trim_start_matches(['"', '\'', '`']);
    let t = t.trim_end_matches(['"', '\'', '`']);
    re(&BR, r"(?i)<br\s*/?>")
        .replace_all(t, " ")
        .trim()
        .to_string()
}

/// letichat's `sourceLabels`, pattern for pattern: the labels the source gives its ids. Its
/// misreads are kept, because the chat labels elements by it.
pub(crate) fn source_labels(source: &str, diagram_type: &str) -> HashMap<String, String> {
    static SUB: OnceLock<Regex> = OnceLock::new();
    static SKIP: OnceLock<Regex> = OnceLock::new();
    static PIPE: OnceLock<Regex> = OnceLock::new();
    static SHAPE: OnceLock<Regex> = OnceLock::new();
    static ST_ALIAS: OnceLock<Regex> = OnceLock::new();
    static ST_DESC: OnceLock<Regex> = OnceLock::new();
    static ER_ALIAS: OnceLock<Regex> = OnceLock::new();
    static CL_ALIAS: OnceLock<Regex> = OnceLock::new();
    static SQ_ALIAS: OnceLock<Regex> = OnceLock::new();
    static GT_TASK: OnceLock<Regex> = OnceLock::new();
    static GT_SKIP: OnceLock<Regex> = OnceLock::new();
    let mut labels: HashMap<String, String> = HashMap::new();
    let mut set = |id: &str, label: &str| {
        let clean = unquote(label);
        if !id.is_empty() && !clean.is_empty() && !labels.contains_key(id) {
            labels.insert(id.to_string(), clean);
        }
    };
    let (lines, start) = body_lines(source);
    for line in &lines[start..] {
        match diagram_type {
            "flowchart" => {
                if let Some(c) =
                    re(&SUB, r"^\s*subgraph\s+([A-Za-z0-9_-]+)\s*\[(.*?)\]").captures(line)
                {
                    set(&c[1], &c[2]);
                } else if !re(
                    &SKIP,
                    r"^\s*(subgraph|classDef|class|style|linkStyle|click)(?:[^A-Za-z0-9_]|$)",
                )
                .is_match(line)
                {
                    let piped = re(&PIPE, r"\|[^|]*\|").replace_all(line, " ");
                    let shape = re(
                        &SHAPE,
                        r"([A-Za-z0-9_][A-Za-z0-9_-]*)\s*(?:\[\[|\[\(|\(\(\(|\(\(|\(\[|\{\{|\[/|\[\\|\[|\(|\{|>)(.*?)(?:\]\]|\)\]|\)\)\)|\)\)|\]\)|\}\}|/\]|\\\]|\]|\)|\})",
                    );
                    for c in shape.captures_iter(&piped) {
                        set(&c[1], &c[2]);
                    }
                }
            }
            "state" => {
                let alias =
                    re(&ST_ALIAS, r#"^\s*state\s+"(.+?)"\s+as\s+([A-Za-z0-9_-]+)"#).captures(line);
                let described = re(&ST_DESC, r"^\s*([A-Za-z0-9_-]+)\s*:\s*(.+)$").captures(line);
                if let Some(c) = alias {
                    set(&c[2], &c[1]);
                } else if let Some(c) = described
                    && !line.contains("-->")
                {
                    set(&c[1], &c[2]);
                }
            }
            "er" => {
                if let Some(c) =
                    re(&ER_ALIAS, r#"^\s*([A-Za-z0-9_-]+)\s*\[\s*"(.+?)"\s*\]"#).captures(line)
                {
                    set(&c[1], &c[2]);
                }
            }
            "class" => {
                if let Some(c) = re(
                    &CL_ALIAS,
                    r#"^\s*class\s+([A-Za-z0-9_-]+)\s*\[\s*"(.+?)"\s*\]"#,
                )
                .captures(line)
                {
                    set(&c[1], &c[2]);
                }
            }
            "sequence" => {
                if let Some(c) = re(
                    &SQ_ALIAS,
                    r"^\s*(?:participant|actor)\s+([A-Za-z0-9_-]+)\s+as\s+(.+)$",
                )
                .captures(line)
                {
                    set(&c[1], &c[2]);
                }
            }
            "gantt" => {
                let task = re(
                    &GT_TASK,
                    r"^\s*([^:%\n][^:\n]*?)\s*:\s*(?:(?:crit|done|active|milestone)\s*,\s*)*([A-Za-z_][A-Za-z0-9_-]*)\s*,",
                )
                .captures(line);
                if let Some(c) = task
                    && !re(
                        &GT_SKIP,
                        r"^\s*(title|dateFormat|axisFormat|section|excludes|todayMarker)(?:[^A-Za-z0-9_]|$)",
                    )
                    .is_match(line)
                {
                    set(&c[2], &c[1]);
                }
            }
            _ => return labels,
        }
    }
    labels
}

/// Read a source. Types whose drawing names no source ids, and a structured source that gave
/// none, select by line.
pub(crate) fn parse(source: &str) -> Doc {
    let diagram_type = diagram_type_of(source);
    let title = diagram_title_of(source);
    let structured = if STRUCTURED.contains(&diagram_type.as_str()) {
        let (lines, start) = body_lines(source);
        let body: Vec<&str> = lines[start..].to_vec();
        let mut els = match diagram_type.as_str() {
            "flowchart" => flowchart(&body),
            "class" => class(&body),
            "state" => state(&body),
            "er" => er(&body),
            "sequence" => sequence(&body),
            _ => gantt(&body),
        };
        let labels = source_labels(source, &diagram_type);
        for e in &mut els {
            if e.kind == SelKind::Node
                && let Some(l) = labels.get(&e.id)
            {
                e.label = l.clone();
            }
            if e.label.is_empty() {
                e.label = e.id.clone();
            }
        }
        els
    } else {
        Vec::new()
    };
    let elements = if structured.is_empty() {
        line_elements(source)
    } else {
        structured
    };
    Doc {
        diagram_type,
        title,
        elements,
    }
}

/// Every line after the header that says something, as `line/<n>`.
fn line_elements(source: &str) -> Vec<Elem> {
    let (lines, start) = body_lines(source);
    let mut out = Vec::new();
    let mut header = true;
    for (i, raw) in lines.iter().enumerate() {
        let text = raw.trim();
        if i < start || text.is_empty() || text.starts_with("%%") {
            continue;
        }
        if header {
            header = false;
            continue;
        }
        out.push(Elem {
            path: format!("line/{}", i + 1),
            kind: SelKind::Span,
            id: (i + 1).to_string(),
            label: text.to_string(),
            connects: None,
            link_index: None,
            cluster: false,
        });
    }
    out
}

/// The statements of a body: lines split at `;` outside quotes and brackets, comments and the
/// header dropped.
fn statements<'a>(body: &[&'a str]) -> Vec<&'a str> {
    let mut out = Vec::new();
    let mut header = true;
    for line in body {
        let t = line.trim();
        if t.is_empty() || t.starts_with("%%") {
            continue;
        }
        if header {
            header = false;
            // `graph TD; A-->B` keeps what follows the header.
            if let Some((_, rest)) = line.split_once(';') {
                out.extend(split_semis(rest));
            }
            continue;
        }
        out.extend(split_semis(line));
    }
    out
}

fn split_semis(line: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut quote = false;
    let mut from = 0;
    for (i, c) in line.char_indices() {
        match c {
            '"' => quote = !quote,
            '[' | '(' | '{' if !quote => depth += 1,
            ']' | ')' | '}' if !quote => depth -= 1,
            ';' if !quote && depth <= 0 => {
                out.push(&line[from..i]);
                from = i + 1;
            }
            _ => {}
        }
    }
    out.push(&line[from..]);
    out.into_iter().filter(|s| !s.trim().is_empty()).collect()
}

fn elem(path: String, kind: SelKind, id: &str, label: &str) -> Elem {
    Elem {
        path,
        kind,
        id: id.to_string(),
        label: label.to_string(),
        connects: None,
        link_index: None,
        cluster: false,
    }
}

// --- flowchart ---------------------------------------------------------------------------

struct Flow {
    nodes: Vec<(String, String)>,
    clusters: Vec<(String, String)>,
    edges: Vec<Elem>,
}

impl Flow {
    fn node(&mut self, id: &str, text: Option<String>) {
        match self.nodes.iter_mut().find(|(n, _)| n == id) {
            Some((_, l)) => {
                if l.is_empty()
                    && let Some(t) = text
                {
                    *l = t;
                }
            }
            None => self.nodes.push((id.to_string(), text.unwrap_or_default())),
        }
    }
}

fn is_id_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// A node reference at the start of `s`: its id, its shape's text, and what follows.
fn flow_node(s: &str) -> Option<(String, Option<String>, &str)> {
    let s = s.trim_start();
    let b: Vec<(usize, char)> = s.char_indices().collect();
    let mut i = 0;
    while i < b.len() {
        let c = b[i].1;
        if is_id_char(c) || c == '.' {
            i += 1;
            continue;
        }
        // A dash inside an id: `n_1-x`, never the start of a link (`--`, `-.`, `->`).
        if c == '-' && i > 0 && b.get(i + 1).is_some_and(|(_, n)| is_id_char(*n)) {
            i += 1;
            continue;
        }
        break;
    }
    if i == 0 {
        return None;
    }
    let end = b.get(i).map_or(s.len(), |(at, _)| *at);
    let id = s[..end].to_string();
    let mut rest = &s[end..];
    let mut text = None;
    if let Some(r) = rest.strip_prefix("@{") {
        // `A@{ shape: rect, label: "x" }`
        let close = r.find('}').unwrap_or(r.len());
        let inner = &r[..close];
        static LABEL: OnceLock<Regex> = OnceLock::new();
        text = re(&LABEL, r#"label:\s*"([^"]*)""#)
            .captures(inner)
            .map(|c| c[1].to_string());
        rest = &r[(close + 1).min(r.len())..];
    } else if rest.starts_with(['[', '(', '{', '>']) {
        let (t, after) = shape_text(rest);
        text = Some(t);
        rest = after;
    }
    if let Some(r) = rest.strip_prefix(":::") {
        let n = r
            .find(|c: char| !(is_id_char(c) || c == '-'))
            .unwrap_or(r.len());
        rest = &r[n..];
    }
    Some((id, text, rest))
}

/// The text inside a shape and what follows it: `[x]`, `([x])`, `{{x}}`, `[/x/]`, `>x]`, quoted.
fn shape_text(s: &str) -> (String, &str) {
    let open_len = s
        .find(|c: char| !matches!(c, '[' | '(' | '{' | '>' | '/' | '\\'))
        .unwrap_or(s.len());
    let mut quote = false;
    let mut close = s.len();
    for (i, c) in s.char_indices().skip(open_len) {
        if c == '"' {
            quote = !quote;
        } else if !quote && matches!(c, ']' | ')' | '}') {
            close = i;
            break;
        }
    }
    let inner = &s[open_len..close];
    let inner = inner.trim_end_matches(['/', '\\', ']', ')', '}']);
    let mut after = close;
    for (i, c) in s[close..].char_indices() {
        if matches!(c, ']' | ')' | '}') {
            after = close + i + 1;
        } else {
            break;
        }
    }
    (unquote(inner), &s[after..])
}

/// A link at the start of `s`: its text, and what follows. `-->`, `---`, `-.->`, `==>`, `~~~`,
/// `<-->`, `--o`, `--x`, `-- text -->`, `-->|text|`.
fn flow_link(s: &str) -> Option<(Option<String>, &str)> {
    static PLAIN: OnceLock<Regex> = OnceLock::new();
    static TEXTED: OnceLock<Regex> = OnceLock::new();
    static PIPE: OnceLock<Regex> = OnceLock::new();
    let s = s.trim_start();
    let texted = re(
        &TEXTED,
        r"^[xo<]?(?:--|==|-\.)\s+(.+?)\s+(?:-{2,}[->ox]|={2,}[=>ox]|\.+-[>ox]?|-{3,})",
    );
    let plain = re(
        &PLAIN,
        r"^(?:[xo<]?-{2,}[->ox]|[xo<]?={2,}[=>ox]|[xo<]?-\.+-[>ox]?|~{3,})",
    );
    let (mut text, mut rest) = if let Some(c) = texted.captures(s) {
        (Some(unquote(&c[1])), &s[c.get(0).expect("whole").end()..])
    } else {
        (None, &s[plain.find(s)?.end()..])
    };
    if let Some(c) = re(&PIPE, r"^\s*\|([^|]*)\|").captures(rest) {
        text = Some(unquote(&c[1]));
        rest = &rest[c.get(0).expect("whole").end()..];
    }
    Some((text, rest))
}

fn flowchart(body: &[&str]) -> Vec<Elem> {
    static SUB: OnceLock<Regex> = OnceLock::new();
    static KEYWORD: OnceLock<Regex> = OnceLock::new();
    static EDGE_ID: OnceLock<Regex> = OnceLock::new();
    let mut f = Flow {
        nodes: Vec::new(),
        clusters: Vec::new(),
        edges: Vec::new(),
    };
    let mut subgraphs = 0usize;
    for st in statements(body) {
        let t = st.trim();
        if let Some(c) = re(
            &SUB,
            r#"^subgraph(?:\s+([A-Za-z0-9_.-]+))?\s*(?:\[(.*?)\]|"(.*?)")?\s*$"#,
        )
        .captures(t)
        {
            let quoted = c.get(3).map(|m| m.as_str().to_string());
            let (id, label) = match (c.get(1), c.get(2)) {
                (Some(id), l) => (
                    id.as_str().to_string(),
                    l.map(|m| unquote(m.as_str()))
                        .unwrap_or_else(|| id.as_str().to_string()),
                ),
                (None, _) => (format!("subGraph{subgraphs}"), quoted.unwrap_or_default()),
            };
            subgraphs += 1;
            f.clusters.push((id, label));
            continue;
        }
        if let Some(title) = t.strip_prefix("subgraph ") {
            // `subgraph One two` - the title is the id's first word.
            let id = title.split_whitespace().next().unwrap_or("");
            subgraphs += 1;
            f.clusters.push((id.to_string(), title.trim().to_string()));
            continue;
        }
        if re(
            &KEYWORD,
            r"^(end|classDef|class|style|linkStyle|click|direction|accTitle|accDescr)(?:[^A-Za-z0-9_]|$)",
        )
        .is_match(t)
        {
            continue;
        }
        // A chain: groups of `&`-joined nodes between links.
        let mut prev: Vec<String> = Vec::new();
        let mut rest = t;
        let mut pending: Option<(Option<String>, Option<String>)> = None;
        loop {
            let mut group: Vec<String> = Vec::new();
            while let Some((id, text, after)) = flow_node(rest) {
                f.node(&id, text);
                group.push(id);
                rest = after.trim_start();
                match rest.strip_prefix('&') {
                    Some(r) => rest = r,
                    None => break,
                }
            }
            if group.is_empty() {
                break;
            }
            if let Some((edge_id, text)) = pending.take() {
                for a in &prev {
                    for b in &group {
                        add_edge(&mut f, a, b, edge_id.clone(), text.clone());
                    }
                }
            }
            // An edge's own id: `A e1@--> B`.
            let mut edge_id = None;
            if let Some(c) = re(&EDGE_ID, r"^([A-Za-z0-9_-]+)@").captures(rest)
                && !rest[c.get(0).expect("whole").end()..].starts_with('{')
            {
                edge_id = Some(c[1].to_string());
                rest = &rest[c.get(0).expect("whole").end()..];
            }
            match flow_link(rest) {
                Some((text, after)) => {
                    pending = Some((edge_id, text));
                    rest = after;
                    prev = group;
                }
                None => break,
            }
        }
    }
    let cluster_ids: Vec<String> = f.clusters.iter().map(|(id, _)| id.clone()).collect();
    let mut out: Vec<Elem> = f
        .nodes
        .iter()
        .filter(|(id, _)| !cluster_ids.contains(id))
        .map(|(id, text)| elem(format!("node/{id}"), SelKind::Node, id, text))
        .collect();
    out.extend(f.clusters.iter().map(|(id, label)| Elem {
        cluster: true,
        ..elem(format!("node/{id}"), SelKind::Node, id, label)
    }));
    out.extend(f.edges);
    out
}

fn add_edge(f: &mut Flow, a: &str, b: &str, id: Option<String>, text: Option<String>) {
    let same = f
        .edges
        .iter()
        .filter(|e| e.connects.as_ref().is_some_and(|(x, y)| x == a && y == b))
        .count();
    let id = id.unwrap_or_else(|| {
        let n = if same == 0 { 0 } else { same + 1 };
        format!("L_{a}_{b}_{n}")
    });
    let index = f.edges.len();
    f.edges.push(Elem {
        connects: Some((a.to_string(), b.to_string())),
        link_index: Some(index),
        ..elem(
            format!("edge/{id}"),
            SelKind::Edge,
            &id,
            &text.unwrap_or_default(),
        )
    });
}

// --- class ------------------------------------------------------------------------------

fn class(body: &[&str]) -> Vec<Elem> {
    static REL: OnceLock<Regex> = OnceLock::new();
    static DECL: OnceLock<Regex> = OnceLock::new();
    static MEMBER: OnceLock<Regex> = OnceLock::new();
    let rel = re(
        &REL,
        r#"^\s*([A-Za-z0-9_-]+)(?:~[^~]*~)?\s*(?:"[^"]*"\s*)?([<|*o(x]*(?:--|\.\.)[>|*o)x]*)\s*(?:"[^"]*"\s*)?([A-Za-z0-9_-]+)(?:~[^~]*~)?\s*(?::\s*(.*))?$"#,
    );
    let decl = re(&DECL, r"^\s*class\s+([A-Za-z0-9_-]+)");
    let member = re(&MEMBER, r"^\s*([A-Za-z0-9_-]+)\s*:\s*(.+)$");
    let mut classes: Vec<(String, Vec<String>)> = Vec::new();
    let mut edges: Vec<Elem> = Vec::new();
    let add = |classes: &mut Vec<(String, Vec<String>)>, id: &str| {
        if !classes.iter().any(|(c, _)| c == id) {
            classes.push((id.to_string(), Vec::new()));
        }
    };
    let mut open: Option<String> = None;
    for line in statements(body) {
        let t = line.trim();
        if let Some(c) = &open {
            if t.starts_with('}') {
                open = None;
            } else if let Some(slot) = classes.iter_mut().find(|(n, _)| n == c) {
                slot.1.push(t.to_string());
            }
            continue;
        }
        if let Some(c) = decl.captures(t) {
            add(&mut classes, &c[1]);
            if t.ends_with('{') {
                open = Some(c[1].to_string());
            }
            continue;
        }
        if let Some(c) = rel.captures(t) {
            add(&mut classes, &c[1]);
            add(&mut classes, &c[3]);
            let id = format!("id_{}_{}_{}", &c[1], &c[3], edges.len() + 1);
            edges.push(Elem {
                connects: Some((c[1].to_string(), c[3].to_string())),
                ..elem(
                    format!("edge/{id}"),
                    SelKind::Edge,
                    &id,
                    &c.get(4).map(|m| unquote(m.as_str())).unwrap_or_default(),
                )
            });
            continue;
        }
        if t.starts_with("note") || t.starts_with("<<") || t.starts_with("namespace") {
            continue;
        }
        if let Some(c) = member.captures(t) {
            add(&mut classes, &c[1]);
            if let Some(slot) = classes.iter_mut().find(|(n, _)| n == &c[1]) {
                slot.1.push(c[2].trim().to_string());
            }
        }
    }
    // A class is drawn with its members under its name: the chat labels it by that text.
    let mut out: Vec<Elem> = classes
        .iter()
        .map(|(id, members)| {
            let mut label = id.clone();
            for m in members {
                label.push(' ');
                label.push_str(m);
            }
            elem(format!("node/{id}"), SelKind::Node, id, &label)
        })
        .collect();
    out.extend(edges);
    out
}

// --- state ------------------------------------------------------------------------------

fn state(body: &[&str]) -> Vec<Elem> {
    static TRANS: OnceLock<Regex> = OnceLock::new();
    static DECL: OnceLock<Regex> = OnceLock::new();
    static DESC: OnceLock<Regex> = OnceLock::new();
    let trans = re(
        &TRANS,
        r"^\s*(\[\*\]|[A-Za-z0-9_-]+)\s*-->\s*(\[\*\]|[A-Za-z0-9_-]+)\s*(?::\s*(.*))?$",
    );
    let decl = re(&DECL, r#"^\s*state\s+(?:"[^"]*"\s+as\s+)?([A-Za-z0-9_-]+)"#);
    let desc = re(&DESC, r"^\s*([A-Za-z0-9_-]+)\s*:");
    let mut states: Vec<String> = Vec::new();
    let mut edges: Vec<Elem> = Vec::new();
    let add = |states: &mut Vec<String>, id: &str| {
        if id != "[*]" && !states.iter().any(|s| s == id) {
            states.push(id.to_string());
        }
    };
    let mut in_note = false;
    for line in statements(body) {
        let t = line.trim();
        if in_note {
            in_note = !t.starts_with("end note");
            continue;
        }
        if t.starts_with("note ") {
            in_note = !t.contains(':');
            continue;
        }
        if let Some(c) = trans.captures(t) {
            add(&mut states, &c[1]);
            add(&mut states, &c[2]);
            let id = format!("edge{}", edges.len());
            edges.push(Elem {
                connects: Some((c[1].to_string(), c[2].to_string())),
                ..elem(
                    format!("edge/{id}"),
                    SelKind::Edge,
                    &id,
                    &c.get(3).map(|m| unquote(m.as_str())).unwrap_or_default(),
                )
            });
            continue;
        }
        if let Some(c) = decl.captures(t) {
            add(&mut states, &c[1]);
            continue;
        }
        if t.starts_with("classDef") || t.starts_with("class ") || t.starts_with("direction") {
            continue;
        }
        if let Some(c) = desc.captures(t) {
            add(&mut states, &c[1]);
        }
    }
    let mut out: Vec<Elem> = states
        .iter()
        .map(|id| elem(format!("node/{id}"), SelKind::Node, id, ""))
        .collect();
    out.extend(edges);
    out
}

// --- er ---------------------------------------------------------------------------------

fn er(body: &[&str]) -> Vec<Elem> {
    static REL: OnceLock<Regex> = OnceLock::new();
    static ENT: OnceLock<Regex> = OnceLock::new();
    let rel = re(
        &REL,
        r#"^\s*([A-Za-z0-9_-]+)\s*(?:\[[^\]]*\])?\s*([|}o{]{1,2}(?:--|\.\.)[|}o{]{1,2})\s*([A-Za-z0-9_-]+)\s*(?::\s*(.*))?$"#,
    );
    let ent = re(&ENT, r"^\s*([A-Za-z0-9_-]+)\s*(?:\[[^\]]*\])?\s*\{?\s*$");
    let mut ents: Vec<String> = Vec::new();
    let mut rels: Vec<(String, String, String)> = Vec::new();
    let add = |ents: &mut Vec<String>, id: &str| {
        if !ents.iter().any(|e| e == id) {
            ents.push(id.to_string());
        }
    };
    let mut open = false;
    for line in statements(body) {
        let t = line.trim();
        if open {
            open = !t.starts_with('}');
            continue;
        }
        if let Some(c) = rel.captures(t) {
            add(&mut ents, &c[1]);
            add(&mut ents, &c[3]);
            rels.push((
                c[1].to_string(),
                c[3].to_string(),
                c.get(4).map(|m| unquote(m.as_str())).unwrap_or_default(),
            ));
            continue;
        }
        if let Some(c) = ent.captures(t) {
            add(&mut ents, &c[1]);
            open = t.ends_with('{');
        }
    }
    let idx = |id: &str| ents.iter().position(|e| e == id).unwrap_or(0);
    let mut out: Vec<Elem> = ents
        .iter()
        .map(|id| elem(format!("node/{id}"), SelKind::Node, id, ""))
        .collect();
    for (n, (a, b, label)) in rels.iter().enumerate() {
        let id = format!("id_entity-{a}-{}_entity-{b}-{}_{n}", idx(a), idx(b));
        out.push(Elem {
            connects: Some((a.clone(), b.clone())),
            ..elem(format!("edge/{id}"), SelKind::Edge, &id, label)
        });
    }
    out
}

// --- sequence ---------------------------------------------------------------------------

fn sequence(body: &[&str]) -> Vec<Elem> {
    static ACTOR: OnceLock<Regex> = OnceLock::new();
    static MSG: OnceLock<Regex> = OnceLock::new();
    static NOTE: OnceLock<Regex> = OnceLock::new();
    static ACT: OnceLock<Regex> = OnceLock::new();
    let actor = re(
        &ACTOR,
        r"^\s*(?:create\s+)?(?:participant|actor)\s+([A-Za-z0-9_-]+)(?:\s+as\s+(.+))?\s*$",
    );
    let msg = re(
        &MSG,
        r"^\s*([^\s:<>+-][^:<>]*?)\s*(<<-->>|<<->>|-->>|->>|-->|->|--x|-x|--\)|-\))\s*([+-]?)\s*([^:]+?)\s*:(.*)$",
    );
    let note = re(
        &NOTE,
        r"(?i)^\s*note\s+(?:left of|right of|over)\s+([^:]+?)\s*:(.*)$",
    );
    let act = re(&ACT, r"^\s*(activate|deactivate)\s+(\S+)");
    let mut actors: Vec<(String, String)> = Vec::new();
    let mut out: Vec<Elem> = Vec::new();
    let add = |actors: &mut Vec<(String, String)>, id: &str| {
        if !actors.iter().any(|(a, _)| a == id) {
            actors.push((id.to_string(), String::new()));
        }
    };
    let mut n = 0usize;
    // Which open blocks are boxes: a box's `end` is not a statement.
    let mut blocks: Vec<bool> = Vec::new();
    for line in statements(body) {
        let t = line.trim();
        let word = t.split_whitespace().next().unwrap_or("");
        if let Some(c) = actor.captures(t) {
            add(&mut actors, &c[1]);
            continue;
        }
        if word == "box" {
            blocks.push(true);
            continue;
        }
        if matches!(
            word,
            "loop" | "alt" | "opt" | "par" | "rect" | "critical" | "break"
        ) {
            blocks.push(false);
            n += 1;
            continue;
        }
        if matches!(word, "else" | "and" | "option") {
            n += 1;
            continue;
        }
        if word == "end" {
            if !blocks.pop().unwrap_or(false) {
                n += 1;
            }
            continue;
        }
        if word == "autonumber" {
            n += 1;
            continue;
        }
        if act.is_match(t) {
            n += 1;
            continue;
        }
        if let Some(c) = note.captures(t) {
            let id = format!("i{n}");
            out.push(elem(
                format!("label/{id}"),
                SelKind::Label,
                &id,
                &unquote(&c[2]),
            ));
            n += 1;
            continue;
        }
        if let Some(c) = msg.captures(t) {
            let from = c[1].trim().to_string();
            let to = c[4].trim().to_string();
            add(&mut actors, &from);
            add(&mut actors, &to);
            let id = format!("i{n}");
            out.push(Elem {
                connects: Some((from, to)),
                ..elem(format!("edge/{id}"), SelKind::Edge, &id, &unquote(&c[5]))
            });
            n += 1;
            // `->>+B` and `-->>-A` each add an activation after the message.
            if !c[3].is_empty() {
                n += 1;
            }
        }
    }
    let mut all: Vec<Elem> = actors
        .iter()
        .map(|(id, _)| elem(format!("node/{id}"), SelKind::Node, id, ""))
        .collect();
    all.extend(out);
    all
}

// --- gantt ------------------------------------------------------------------------------

fn gantt(body: &[&str]) -> Vec<Elem> {
    static SKIP: OnceLock<Regex> = OnceLock::new();
    let skip = re(
        &SKIP,
        r"^\s*(title|dateFormat|axisFormat|section|excludes|includes|todayMarker|tickInterval|weekday|weekend|displayMode|inclusiveEndDates|topAxis|accTitle|accDescr|click)(?:[^A-Za-z0-9_]|$)",
    );
    let mut out = Vec::new();
    let mut auto = 0usize;
    for line in statements(body) {
        if skip.is_match(line) {
            continue;
        }
        let Some((name, data)) = line.split_once(':') else {
            continue;
        };
        let mut parts: Vec<&str> = data.split(',').map(str::trim).collect();
        while parts
            .first()
            .is_some_and(|p| matches!(*p, "crit" | "done" | "active" | "milestone"))
        {
            parts.remove(0);
        }
        let id = if parts.len() >= 3 {
            parts[0].to_string()
        } else {
            auto += 1;
            format!("task{auto}")
        };
        out.push(elem(format!("node/{id}"), SelKind::Node, &id, name.trim()));
    }
    out
}

// --- what the block and the picture need ------------------------------------------------

fn word_re(id: &str) -> Regex {
    Regex::new(&format!(
        r"(^|[^A-Za-z0-9_-]){}($|[^A-Za-z0-9_-])",
        regex::escape(id)
    ))
    .expect("an escaped id")
}

/// Source lines naming every one of `ids`, 1-based, at most `max`: letichat's `linesNaming`.
pub(crate) fn lines_naming(source: &str, ids: &[&str], max: usize) -> Vec<(u32, String)> {
    let res: Vec<Regex> = ids.iter().map(|id| word_re(id)).collect();
    let mut out = Vec::new();
    for (i, line) in source.split('\n').enumerate() {
        if out.len() < max && res.iter().all(|r| r.is_match(line)) {
            out.push(((i + 1) as u32, line.trim().to_string()));
        }
    }
    out
}

/// A line span's quote: its exact text and 32 characters either side, as letichat stores it.
pub(crate) fn line_quote(source: &str, line: usize) -> serde_json::Value {
    let lines: Vec<&str> = source.split('\n').collect();
    let get = |n: usize| -> &str {
        n.checked_sub(1)
            .and_then(|i| lines.get(i))
            .copied()
            .unwrap_or("")
    };
    let prev = get(line - 1);
    let prefix: String = {
        let n = prev.chars().count();
        prev.chars().skip(n.saturating_sub(32)).collect()
    };
    let suffix: String = get(line + 1).chars().take(32).collect();
    serde_json::json!({
        "type": "TextQuoteSelector",
        "exact": get(line),
        "prefix": prefix,
        "suffix": suffix,
    })
}

/// The line a quote now sits on: letichat's `findLine`. `None` when gone or ambiguous.
pub(crate) fn find_line(source: &str, selector: &serde_json::Value) -> Option<usize> {
    if selector.get("type")?.as_str()? != "TextQuoteSelector" {
        return None;
    }
    let exact = selector.get("exact")?.as_str()?;
    let prefix = selector
        .get("prefix")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let suffix = selector
        .get("suffix")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let lines: Vec<&str> = source.split('\n').collect();
    let hits: Vec<usize> = (0..lines.len())
        .filter(|i| lines[*i] == exact)
        .map(|i| i + 1)
        .collect();
    let before = |l: usize| {
        let p = if l >= 2 { lines[l - 2] } else { "" };
        let n = p.chars().count();
        p.chars().skip(n.saturating_sub(32)).collect::<String>() == prefix
    };
    let after = |l: usize| {
        lines
            .get(l)
            .map(|s| s.chars().take(32).collect::<String>())
            .unwrap_or_default()
            == suffix
    };
    let in_place: Vec<usize> = hits
        .iter()
        .copied()
        .filter(|l| before(*l) && after(*l))
        .collect();
    if in_place.len() == 1 {
        return Some(in_place[0]);
    }
    let moved: Vec<usize> = hits
        .iter()
        .copied()
        .filter(|l| before(*l) || after(*l))
        .collect();
    (hits.len() == 1 && moved.len() == 1).then(|| moved[0])
}

/// The colour a ticked element is outlined in, and the one under the cursor.
pub(crate) const TICK: &str = "#e8590c";
pub(crate) const CURSOR: &str = "#1c7ed6";

/// The same source with the ticked elements and the cursor outlined, by the styling the diagram
/// type accepts: `style` and `linkStyle` in a flowchart, `style` in class and ER diagrams, a
/// `classDef` in a state diagram. `None` when nothing can be marked in this type.
pub(crate) fn highlighted(
    source: &str,
    doc: &Doc,
    ticked: &[&str],
    cursor: Option<&str>,
) -> Option<String> {
    let mut lines: Vec<String> = Vec::new();
    let mut state_tick: Vec<&str> = Vec::new();
    let mut state_cur: Vec<&str> = Vec::new();
    for e in &doc.elements {
        let on = ticked.contains(&e.path.as_str());
        let here = cursor == Some(e.path.as_str());
        if !on && !here {
            continue;
        }
        let colour = if on { TICK } else { CURSOR };
        let dash = if here { ",stroke-dasharray:6 3" } else { "" };
        let style = format!("stroke:{colour},stroke-width:4px{dash}");
        match (doc.diagram_type.as_str(), e.kind) {
            ("flowchart", SelKind::Edge) => {
                if let Some(i) = e.link_index {
                    lines.push(format!("  linkStyle {i} {style}"));
                }
            }
            ("flowchart" | "class" | "er", SelKind::Node) => {
                lines.push(format!("  style {} {style}", e.id));
            }
            ("state", SelKind::Node) => {
                if here {
                    state_cur.push(&e.id);
                } else {
                    state_tick.push(&e.id);
                }
            }
            _ => {}
        }
    }
    if doc.diagram_type == "state" {
        if !state_tick.is_empty() {
            lines.push(format!("  classDef lbsel stroke:{TICK},stroke-width:4px"));
            lines.push(format!("  class {} lbsel", state_tick.join(",")));
        }
        if !state_cur.is_empty() {
            lines.push(format!(
                "  classDef lbcur stroke:{CURSOR},stroke-width:4px,stroke-dasharray:6 3"
            ));
            lines.push(format!("  class {} lbcur", state_cur.join(",")));
        }
    }
    if !matches!(
        doc.diagram_type.as_str(),
        "flowchart" | "class" | "er" | "state"
    ) {
        return None;
    }
    let mut out = source.trim_end_matches('\n').to_string();
    for l in lines {
        out.push('\n');
        out.push_str(&l);
    }
    Some(out)
}
