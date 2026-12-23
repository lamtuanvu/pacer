//! The TypeScript plugin's answers (`test/fixtures/m3-n6/design-tools.json`, written by
//! `scripts/m3-n6c1-fixtures.ts`), replayed: the same calls over the same in-memory folders give the same
//! answers and write the same bytes.
#![allow(clippy::unwrap_used)]
use base64::{Engine, engine::general_purpose::STANDARD};
use pacer_design::{Design, ID};
use pacer_foundation::Ctx;
use pacer_plugin_ops::bundled::{Builtin, BuiltinCaps};
use serde_json::{Map, Value, json};
use std::{collections::BTreeMap, future::Future, path::Path, pin::Pin};

const PROJECT: &str = "cnv-abcdefghij";

/// The host's side of `fs.tree` over maps, as the script's.
struct Trees {
    project: Map<String, Value>,
    source: Option<Map<String, Value>>,
    source_path: String,
}

impl Trees {
    fn answer(&mut self, method: &str, p: &Value) -> Result<Value, (String, String)> {
        let fail = |code: &str, text: &str| Err((code.to_owned(), text.to_owned()));
        let gone = || {
            fail(
                "not_found",
                "no such file or directory in the granted directory",
            )
        };
        if method == "capability.fs.tree.roots" {
            let mut trees = vec![json!({"tree": "t0", "name": format!("project-{PROJECT}"),
                "path": "/repo/design", "mode": "read-write"})];
            if self.source.is_some() {
                trees.push(json!({"tree": "t1", "name": format!("source-{PROJECT}"),
                    "path": self.source_path, "mode": "read"}));
            }
            return Ok(json!({"trees": trees}));
        }
        let own = p["tree"] == "t0";
        let files = match (own, &mut self.source) {
            (true, _) => &mut self.project,
            (false, Some(source)) if p["tree"] == "t1" => source,
            _ => {
                return fail(
                    "capability_denied",
                    "that directory was not granted to this call",
                );
            }
        };
        let path = p["path"].as_str().unwrap_or_default();
        match method {
            "capability.fs.tree.list" => {
                let prefix = if path.is_empty() {
                    String::new()
                } else {
                    format!("{path}/")
                };
                let mut seen: BTreeMap<&str, &str> = BTreeMap::new();
                for file in files.keys().filter_map(|f| f.strip_prefix(&prefix)) {
                    match file.split_once('/') {
                        Some((name, _)) => seen.insert(name, "directory"),
                        None => seen.insert(file, "file"),
                    };
                }
                if !path.is_empty() && seen.is_empty() {
                    return gone();
                }
                let after = p["after"].as_str();
                let all: Vec<_> = seen
                    .iter()
                    .filter(|(n, _)| after.is_none_or(|a| **n > a))
                    .collect();
                let entries = all
                    .iter()
                    .take(3)
                    .map(|(n, k)| json!({"name": n, "kind": k}));
                let mut out = json!({"entries": entries.collect::<Vec<_>>(), "skipped": 0});
                if all.len() > 3 {
                    out["next"] = json!(all[2].0);
                }
                Ok(out)
            }
            "capability.fs.tree.read" => {
                let Some(text) = files.get(path).and_then(Value::as_str) else {
                    return gone();
                };
                let from = p["offset"].as_u64().unwrap() as usize;
                let to =
                    (from + (p["length"].as_u64().unwrap() as usize).min(1000)).min(text.len());
                let part = STANDARD.encode(&text.as_bytes()[from.min(to)..to]);
                Ok(json!({"base64": part, "size": text.len(), "mtimeMs": 1}))
            }
            _ if !own => fail("capability_denied", "that directory was granted read-only"),
            _ => {
                let bytes = STANDARD.decode(p["base64"].as_str().unwrap()).unwrap();
                files.insert(path.to_owned(), json!(String::from_utf8(bytes).unwrap()));
                Ok(json!({"bytes": 0}))
            }
        }
    }
}

impl BuiltinCaps for Trees {
    fn capability<'a>(
        &'a mut self,
        method: &'a str,
        params: Value,
    ) -> Pin<Box<dyn Future<Output = Result<Value, (String, String)>> + Send + 'a>> {
        Box::pin(async move { self.answer(method, &params) })
    }
}

fn ctx() -> Ctx {
    Ctx::with("/h".into(), "/h/.pacer".into(), Default::default(), 0.0)
}

/// The parser's own words after this point differ between the two languages.
fn plain(answer: &Value) -> Value {
    let cut = |text: &str| {
        let at = text.find("is not valid JSON: ");
        at.map_or(text.to_owned(), |at| text[..at + 18].to_owned())
    };
    let mut answer = answer.clone();
    if let Some(text) = answer.pointer_mut("/content/0/text") {
        *text = json!(cut(text.as_str().unwrap()));
    }
    answer
}

#[tokio::test]
async fn every_answer_and_file_is_typescripts() {
    let path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test/fixtures/m3-n6/design-tools.json");
    let all: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    let (mut calls, mut wrong) = (0, Vec::new());
    for (name, scenario) in all.as_object().unwrap() {
        let mut trees = Trees {
            project: scenario["project"].as_object().unwrap().clone(),
            source: scenario["source"].as_object().cloned(),
            source_path: scenario["sourcePath"].as_str().unwrap().to_owned(),
        };
        for (i, call) in scenario["calls"].as_array().unwrap().iter().enumerate() {
            let before = trees.project.clone();
            let method = call["method"].as_str().unwrap();
            let answer = Design
                .call(&ctx(), method, call["params"].clone(), &mut trees)
                .await
                .unwrap();
            let (got, want) = (plain(&answer), plain(&call["answer"]));
            if got != want {
                wrong.push(format!(
                    "{name}, call {i}: {}\n  rust {got}\n  ts   {want}",
                    call["params"]
                ));
            }
            let written: Map<String, Value> = (trees.project.iter())
                .filter(|(path, text)| before.get(*path) != Some(text))
                .map(|(path, text)| (path.clone(), text.clone()))
                .collect();
            let written = Value::Object(written);
            if written != call["files"] {
                wrong.push(format!(
                    "{name}, call {i}: files\n  rust {written}\n  ts   {}",
                    call["files"]
                ));
            }
            calls += 1;
        }
    }
    assert!(
        wrong.is_empty(),
        "{} wrong:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
    assert!(calls > 80, "{calls}");
}

/// What is not built yet says so, and a check never reads as a clean board.
#[tokio::test]
async fn tools_of_later_pieces_say_they_are_not_available() {
    let mut trees = Trees {
        project: Map::new(),
        source: None,
        source_path: String::new(),
    };
    let mut ask =
        async |method: &str, params: Value| Design.call(&ctx(), method, params, &mut trees).await;
    for name in ["check", "handoff", "verify"] {
        let answer = ask("mcpTool.call", json!({"name": name, "input": {}}))
            .await
            .unwrap();
        assert_eq!(answer["isError"], true);
        let text = answer["content"][0]["text"].as_str().unwrap();
        assert_eq!(
            text,
            "The design tools are not available in this build yet."
        );
    }
    assert!(ask("canvas.check", json!({})).await.is_err());
    assert!(ask("policy.before", json!({})).await.is_err());
}

/// The plugin reaches the world only through its call's capabilities.
#[test]
fn no_source_file_opens_files_starts_programs_or_uses_the_network() {
    let mut waiting = vec![Path::new(env!("CARGO_MANIFEST_DIR")).join("src")];
    let mut files = 0;
    while let Some(dir) = waiting.pop() {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                waiting.push(path);
                continue;
            }
            files += 1;
            let text = std::fs::read_to_string(&path).unwrap();
            for word in [
                "std::fs",
                "std::process",
                "std::net",
                "std::os",
                "std::env",
                "tokio::",
                "File::",
                "Command::",
            ] {
                assert!(!text.contains(word), "{} uses {word}", path.display());
            }
        }
    }
    assert!(files >= 8);
}

/// The manifest names nothing the plugin would not answer, and its skill is the one the table lists.
#[test]
fn the_skill_and_tools_are_the_manifests() {
    let manifest = &pacer_plugin_ops::bundled::row(ID).unwrap().manifest;
    let skill = &manifest["contributes"]["agentSkill"]["skills"][0];
    assert_eq!(skill["file"], "skill/design.md");
    assert!(pacer_design::SKILL.trim().starts_with('#'));
    for (tool, command) in (manifest["contributes"]["mcpTools"]
        .as_array()
        .unwrap()
        .iter())
    .zip(manifest["contributes"]["commands"].as_array().unwrap())
    {
        assert_eq!(tool["name"], command["name"]);
    }
}
