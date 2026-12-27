//! The shared corpus, from the Rust side: the goldens carry the fences the manifest says, at the
//! registry's versions, and the writers produce each block's bytes. letichat runs the same manifest
//! through its reader.

use std::path::{Path, PathBuf};

use letibot_wire::corpus::{check_found, golden_fences};
use letibot_wire::fence::{self, Found};
use letibot_wire::generate::canonical;
use serde_json::Value;

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn manifest() -> Value {
    let text = std::fs::read_to_string(root().join("crates/wire/fixtures/corpus.json"))
        .expect("the corpus manifest");
    serde_json::from_str(&text).expect("the manifest is JSON")
}

fn strs(v: &Value) -> Vec<&str> {
    v.as_array()
        .expect("an array")
        .iter()
        .map(|s| s.as_str().expect("a string"))
        .collect()
}

#[test]
fn every_golden_carries_the_fences_the_manifest_names() {
    let m = manifest();
    assert_eq!(m["version"], 1);
    for g in m["goldens"].as_array().expect("goldens") {
        let file = g["file"].as_str().expect("file");
        let text = std::fs::read_to_string(root().join(file)).expect(file);
        let found = golden_fences(file, &text).unwrap_or_else(|e| panic!("{file}: {e}"));
        let names: Vec<&str> = found.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(names, strs(&g["fences"]), "{file}");
        for f in &found {
            check_found(f).unwrap_or_else(|e| panic!("{file}: {e}"));
        }
    }
}

/// A new golden that carries a fence joins the corpus, so letichat reads it too.
#[test]
fn every_golden_with_a_fence_is_in_the_manifest() {
    let m = manifest();
    let listed: Vec<&str> = m["goldens"]
        .as_array()
        .expect("goldens")
        .iter()
        .map(|g| g["file"].as_str().expect("file"))
        .collect();
    let dir = "crates/bridge/tests/fixtures/head_api";
    for e in std::fs::read_dir(root().join(dir)).expect(dir).flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if !(name.ends_with(".sse") || name.ends_with(".json")) || name == "info.json" {
            continue;
        }
        let text = std::fs::read_to_string(e.path()).expect("golden");
        let file = format!("{dir}/{name}");
        if !golden_fences(&file, &text).unwrap_or_default().is_empty() {
            assert!(
                listed.contains(&file.as_str()),
                "{file} carries a fence and is not listed"
            );
        }
    }
}

#[test]
fn the_writers_produce_each_blocks_bytes_and_the_reader_gets_them_back() {
    let m = manifest();
    let blocks = m["blocks"].as_array().expect("blocks");
    let fences: Vec<&str> = blocks
        .iter()
        .map(|b| b["fence"].as_str().unwrap())
        .collect();
    for f in fence::FENCES {
        assert!(fences.contains(&f.name), "no block case for {}", f.name);
    }
    for b in blocks {
        let case = b["name"].as_str().expect("name");
        let name = b["fence"].as_str().expect("fence");
        let body = canonical(&b["body"]).to_string();
        let fallback = b["fallback"].as_str();
        let registered = fence::get(name).expect(name);
        assert_eq!(fallback.is_some(), registered.fallback, "{case}");
        let written = match fallback {
            Some(fb) => fence::block(name, &body, fb),
            None => fence::bare(name, &body),
        };
        assert_eq!(written, b["bytes"].as_str().expect("bytes"), "{case}");
        let found = fence::scan(&written);
        assert_eq!(
            found,
            [Found {
                name: name.into(),
                body,
                fallback: fallback.map(str::to_string),
            }],
            "{case}"
        );
        check_found(&found[0]).unwrap_or_else(|e| panic!("{case}: {e}"));
    }
}

/// `/v1/info`'s golden answers the registry and the route names.
#[test]
fn the_info_golden_answers_the_registry() {
    let text =
        std::fs::read_to_string(root().join("crates/bridge/tests/fixtures/head_api/info.json"))
            .expect("info golden");
    let start = text.find('{').expect("a body");
    let info: Value = serde_json::from_str(&text[start..]).expect("info is JSON");
    assert_eq!(info["fences"], letibot_wire::fence_versions());
    assert_eq!(strs(&info["routes"]), letibot_wire::ROUTE_NAMES);
    assert_eq!(info["protocol"], letibot_wire::HEAD_API_PROTOCOL);
    assert_eq!(info["oldest_client"], letibot_wire::HEAD_API_OLDEST_CLIENT);
}

fn kind(word: &str) -> letibot_wire::proposal::ProposalKind {
    letibot_wire::proposal::parse_meta(&format!("kind={word}")).kind
}

/// The `proposal` family: the info string, the diff and the person's edit lines, as letichat's
/// `operatorEdit.ts` writes them.
#[test]
fn the_proposal_family_matches_byte_for_byte() {
    use letibot_wire::proposal::{Edit, EditAction, edit_line, fold, parse_meta, unified_diff};
    let m = manifest();
    let p = &m["proposal"];
    for c in p["meta"].as_array().expect("meta") {
        let info = c["info"].as_str().unwrap();
        let meta = parse_meta(info);
        assert_eq!(meta.kind.as_str(), c["kind"], "{info}");
        assert_eq!(meta.id.as_deref(), c["id"].as_str(), "{info}");
        assert_eq!(meta.title.as_deref(), c["title"].as_str(), "{info}");
    }
    for c in p["diff"].as_array().expect("diff") {
        let s = |k: &str| c[k].as_str().unwrap();
        assert_eq!(
            unified_diff(s("before"), s("after"), s("from"), s("to")),
            s("diff"),
            "{c}"
        );
    }
    for c in p["edit"].as_array().expect("edit") {
        let s = |k: &str| c[k].as_str().unwrap().to_string();
        let n = |k: &str| c[k].as_u64().unwrap() as usize;
        let action = match c["action"].as_str().unwrap() {
            "edited" => EditAction::Edited,
            "accepted" => EditAction::Accepted,
            "rejected" => EditAction::Rejected,
            "restored" => EditAction::Restored {
                from_version: n("restored_from"),
            },
            other => panic!("unknown action {other}"),
        };
        let e = Edit {
            id: s("id"),
            kind: kind(&s("kind")),
            action,
            from: n("from"),
            to: n("to"),
            text: s("text"),
            before: s("before"),
        };
        assert_eq!(edit_line(&e), s("line"), "{}", s("name"));
    }
    for c in p["fold"].as_array().expect("fold") {
        let edits: Vec<String> = strs(&c["edits"]).iter().map(|s| s.to_string()).collect();
        assert_eq!(
            fold(c["typed"].as_str().unwrap(), &edits),
            c["prompt"],
            "{c}"
        );
    }
}

/// The component language: one valid document per component, and invalid ones with the pointers
/// the validator must name. letichat's renderer runs the same cases through its `validate`.
#[test]
fn the_ui_cases_validate_as_the_manifest_says() {
    use letibot_wire::ui::{NODES, validate};
    let m = manifest();
    let valid = m["ui"]["valid"].as_array().expect("ui.valid");
    for n in NODES {
        assert!(
            valid.iter().any(|c| c["doc"]["type"] == n.ty),
            "no valid case for {}",
            n.ty
        );
    }
    for c in valid {
        let issues = validate(&c["doc"]);
        assert!(issues.is_empty(), "{}: {issues:?}", c["name"]);
    }
    for c in m["ui"]["invalid"].as_array().expect("ui.invalid") {
        let got: Vec<String> = validate(&c["doc"]).into_iter().map(|i| i.path).collect();
        assert_eq!(got, strs(&c["paths"]), "{}", c["name"]);
    }
}

/// The `notes` family: the ONE message a batch of diff notes becomes, as `diffnotes::render`
/// writes it - the bytes every head sends the model (`docs/diff-notes.md` §5).
#[test]
fn the_notes_family_matches_byte_for_byte() {
    use letibot_wire::diffnotes::{Facts, Note, Quoted, render};
    let m = manifest();
    let s = |v: &Value, k: &str| v[k].as_str().unwrap_or("").to_string();
    for c in m["notes"].as_array().expect("notes") {
        let f = &c["facts"];
        let facts = Facts {
            branch: s(f, "branch"),
            base: s(f, "base"),
            merge_base: s(f, "merge_base"),
            head: s(f, "head"),
        };
        let quoted: Vec<Quoted> = c["notes"]
            .as_array()
            .expect("a case's notes")
            .iter()
            .map(|n| Quoted {
                note: Note {
                    file: s(n, "file"),
                    line: n["line"].as_u64().expect("line"),
                    side: serde_json::from_value(n["side"].clone()).expect("a side"),
                    text: s(n, "text"),
                },
                quote: s(n, "quote"),
            })
            .collect();
        assert_eq!(render(&facts, &quoted), s(c, "message"), "{}", s(c, "name"));
    }
}
