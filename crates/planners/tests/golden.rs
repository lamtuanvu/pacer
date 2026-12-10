//! Replays the TypeScript planners' recorded runs (`test/fixtures/planners`, written by
//! `test/planner-goldens.ts`) through the Rust planners in a temp HOME, step by step: the same
//! previews, notes, touched files, file bytes and modes, install manifests and agent commands.
#![allow(clippy::expect_used, clippy::unwrap_used)]
use pacer_agent_connect::ops::{self, Registry, run_effect};
use pacer_foundation::Ctx;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashMap},
    fs,
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
};

fn fixtures() -> Vec<(String, Value)> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test/fixtures/planners");
    let mut out: Vec<(String, Value)> = fs::read_dir(dir)
        .expect("fixtures")
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "json"))
        .map(|e| {
            let text = fs::read_to_string(e.path()).expect("read");
            (
                e.file_name().to_string_lossy().into_owned(),
                serde_json::from_str(&text).expect("json"),
            )
        })
        .collect();
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

/// `.pacer-bak-YYYYMMDD-HHMMSS` carries local time: the stamp is not compared.
fn stamp(text: &str) -> String {
    let marker = ".pacer-bak-";
    let mut out = String::new();
    let mut rest = text;
    while let Some(at) = rest.find(marker) {
        let (head, tail) = rest.split_at(at + marker.len());
        out.push_str(head);
        let b = tail.as_bytes();
        let shaped = b.len() >= 15
            && b[..8].iter().all(u8::is_ascii_digit)
            && b[8] == b'-'
            && b[9..15].iter().all(u8::is_ascii_digit);
        if shaped {
            out.push_str("STAMP");
            rest = &tail[15..];
        } else {
            rest = tail;
        }
    }
    out.push_str(rest);
    out
}

fn norm(value: &Value, home: &str) -> Value {
    let text = stamp(&value.to_string().replace(home, "$HOME"));
    serde_json::from_str(&text).expect("json")
}

struct Sandbox {
    _dir: tempfile::TempDir,
    home: PathBuf,
    pacer_home: PathBuf,
    bin: PathBuf,
}

fn expand(text: &str, home: &Path) -> String {
    text.replace("$HOME", &home.to_string_lossy())
}

fn write_file(path: &Path, text: &str, mode: u32) {
    fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    fs::write(path, text).expect("write");
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).expect("chmod");
}

fn sandbox(fixture: &Value) -> (Sandbox, Ctx) {
    let dir = tempfile::tempdir().expect("tempdir");
    let home = fs::canonicalize(dir.path())
        .expect("canonical")
        .join("home");
    let pacer_home = home.join(".pacer");
    let bin = home.join(".bin");
    fs::create_dir_all(&pacer_home).expect("mkdir");
    fs::set_permissions(&pacer_home, fs::Permissions::from_mode(0o700)).expect("chmod");
    fs::create_dir_all(&bin).expect("mkdir");
    let mut env: HashMap<String, String> = HashMap::new();
    env.insert("PACER_BIN".into(), "/opt/pacer/bin/pacer".into());
    if let Some(mode) = fixture["claude"].as_str() {
        let (calls, state) = (bin.join("calls.log"), bin.join("registered"));
        let reject = if mode == "reject" {
            "[ \"$1 $2\" = \"mcp add\" ] && exit 1\n"
        } else {
            ""
        };
        let script = format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{c}'\n{reject}case \"$1 $2\" in\n  \"mcp add\") printf 1 > '{s}'; exit 0 ;;\n  \"mcp get\") v=0; [ -e '{s}' ] && read v < '{s}'; [ \"$v\" = 1 ] && exit 0; exit 1 ;;\n  \"mcp remove\") v=0; [ -e '{s}' ] && read v < '{s}'; if [ \"$v\" = 1 ]; then printf 0 > '{s}'; exit 0; fi; exit 1 ;;\nesac\nexit 0\n",
            c = calls.display(),
            s = state.display()
        );
        write_file(&bin.join("claude"), &script, 0o700);
        env.insert("PATH".into(), bin.to_string_lossy().into_owned());
    }
    for (k, v) in fixture["env"].as_object().into_iter().flatten() {
        env.insert(k.clone(), expand(v.as_str().expect("env"), &home));
    }
    seed(&home, &fixture["files"]);
    if let Some(strategy) = fixture["strategy"].as_str() {
        fs::write(pacer_home.join("strategy.yaml"), expand(strategy, &home)).expect("strategy");
    }
    let ctx = Ctx::with(home.clone(), pacer_home.clone(), env, 1_700_000_000.0);
    (
        Sandbox {
            _dir: dir,
            home,
            pacer_home,
            bin,
        },
        ctx,
    )
}

fn seed(home: &Path, files: &Value) {
    for (rel, value) in files.as_object().into_iter().flatten() {
        let (text, mode) = match value {
            Value::String(t) => (t.clone(), 0o600),
            v => (
                v["text"].as_str().expect("text").to_string(),
                v["mode"].as_u64().expect("mode") as u32,
            ),
        };
        write_file(&home.join(rel), &expand(&text, home), mode);
    }
}

fn tree(sb: &Sandbox) -> Value {
    fn walk(dir: &Path, sb: &Sandbox, out: &mut Map<String, Value>) {
        let mut entries: Vec<_> = fs::read_dir(dir).expect("dir").flatten().collect();
        entries.sort_by_key(|e| e.file_name());
        for entry in entries {
            let path = entry.path();
            if path == sb.pacer_home || path == sb.bin {
                continue;
            }
            if path.is_dir() {
                walk(&path, sb, out);
                continue;
            }
            let text = fs::read_to_string(&path).expect("text");
            let mut item = Map::new();
            if !path.to_string_lossy().ends_with("/skills/pacer/SKILL.md") {
                item.insert("text".into(), json!(text));
            }
            item.insert(
                "sha256".into(),
                json!(hex(&Sha256::digest(text.as_bytes()))),
            );
            item.insert("size".into(), json!(text.len()));
            item.insert(
                "mode".into(),
                json!(fs::metadata(&path).expect("meta").mode() & 0o777),
            );
            out.insert(path.to_string_lossy().into_owned(), Value::Object(item));
        }
    }
    let mut out = Map::new();
    walk(&sb.home, sb, &mut out);
    norm(&Value::Object(out), &sb.home.to_string_lossy())
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn manifest(sb: &Sandbox) -> Value {
    let text = fs::read_to_string(sb.pacer_home.join("install-manifest.json"))
        .unwrap_or_else(|_| "{\"version\":1,\"planners\":{}}".into());
    let mut doc: Value = serde_json::from_str(&text).expect("manifest");
    for record in doc["planners"]
        .as_object_mut()
        .expect("planners")
        .values_mut()
    {
        if let Some(snapshot) = record.get_mut("undoConnect") {
            snapshot["revision"] = json!("REVISION");
        }
    }
    norm(&doc, &sb.home.to_string_lossy())
}

fn calls(sb: &Sandbox) -> Vec<String> {
    fs::read_to_string(sb.bin.join("calls.log"))
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect()
}

fn code_name(code: pacer_foundation::api::Code) -> String {
    serde_json::to_value(code)
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_default()
}

fn effect(
    ctx: &Ctx,
    registry: &Registry,
    kind: &str,
    params: Value,
) -> Result<Value, (String, String)> {
    run_effect(ctx, registry, &json!({"kind": kind, "params": params}))
        .map_err(|e| (code_name(e.code), e.message))
}

fn run_step(
    sb: &Sandbox,
    ctx: &Ctx,
    registry: &Registry,
    agent: &str,
    step: &Value,
) -> (Value, Option<(String, String)>) {
    let op = step["op"].as_str().expect("op");
    let result: Result<Value, (String, String)> = match op {
        "preview" => effect(ctx, registry, "preview", json!({"agent": agent})).map(|p| {
            let mut out = json!({
                "agent": p["agent"], "files": p["files"], "changes": p["changes"], "undo": p["undo"],
            });
            if p.get("detail").is_some() {
                out["detail"] = p["detail"].clone();
            }
            if let Some(files) = p.get("undoSnapshot").map(|s| s["files"].clone()) {
                out["undoSnapshot"] = json!({"files": files});
            }
            out
        }),
        "connect" if step.get("mcp").is_none() && step.get("mode").is_none() => {
            effect(ctx, registry, "preview", json!({"agent": agent})).and_then(|p| {
                effect(
                    ctx,
                    registry,
                    "connect",
                    json!({"agent": agent, "consent": true, "preview_revision": p["revision"]}),
                )
                .map(|r| {
                    let mut undo = json!({"available": r["undo"]["available"]});
                    if let Some(reason) = r["undo"].get("reason") {
                        undo["reason"] = reason.clone();
                    }
                    json!({"installed": r["installed"], "undo": undo})
                })
            })
        }
        "connect" => {
            let engine = ops::engine(ctx, registry).expect("engine");
            let planner = registry.find(agent).expect("planner");
            let target = registry.targets().target(ctx, agent, true).expect("target");
            let mut env = ops::plan_env(ctx, registry, &*planner, &target).expect("env");
            env.mcp = step.get("mcp").and_then(Value::as_bool);
            if step["mode"] == "reconcile" {
                env.mode = pacer_agent_connect::plan::Mode::Reconcile;
            }
            engine
                .connect(&*planner, env, true, None)
                .map(|o| json!({"installed": o.installed, "notes": o.notes}))
                .map_err(|e| (code_name(e.code), e.message))
        }
        "undo" => {
            let doc: Value = serde_json::from_str(
                &fs::read_to_string(sb.pacer_home.join("install-manifest.json")).unwrap_or_default(),
            )
            .unwrap_or(json!({"planners": {}}));
            let revision = doc["planners"]
                .as_object()
                .into_iter()
                .flatten()
                .find(|(k, _)| k.as_str() == agent || k.starts_with(&format!("{agent}#")))
                .and_then(|(_, r)| r["undoConnect"]["revision"].as_str().map(str::to_string));
            effect(
                ctx,
                registry,
                "undo",
                json!({"agent": agent, "consent": true, "preview_revision": revision}),
            )
        }
        "disconnect" => effect(ctx, registry, "disconnect", json!({"agent": agent})),
        "edit" => {
            let path = sb.home.join(step["path"].as_str().expect("path"));
            let text = match step["text"].as_str() {
                Some(t) => expand(t, &sb.home),
                None => {
                    fs::read_to_string(&path).expect("read") + step["append"].as_str().unwrap_or("")
                }
            };
            fs::write(&path, text).expect("write");
            Ok(Value::Null)
        }
        other => panic!("unknown step {other}"),
    };
    match result {
        Ok(v) => (v, None),
        Err(e) => (Value::Null, Some(e)),
    }
}

#[test]
fn every_recorded_run_replays_byte_for_byte() {
    let registry = pacer_planners::registry();
    let mut failures: Vec<String> = Vec::new();
    for (name, fixture) in fixtures() {
        let (sb, ctx) = sandbox(&fixture);
        let agent = fixture["agent"].as_str().expect("agent").to_string();
        let home = sb.home.to_string_lossy().into_owned();
        let mut seen = 0;
        for (i, step) in fixture["steps"]
            .as_array()
            .expect("steps")
            .iter()
            .enumerate()
        {
            let (mut result, error) = run_step(&sb, &ctx, &registry, &agent, &step["step"]);
            // `records` (the keys a disconnect removed) is the one field the TypeScript result
            // never had; everything else must match.
            if step["step"]["op"] == "disconnect"
                && let Some(map) = result.as_object_mut()
            {
                map.remove("records");
            }
            let at = format!("{name} step {i} {}", step["step"]);
            // Deliberate deviation (S4.5): the TypeScript `agent.disconnect` looked only at the
            // agent's own record and left `claude-code#work` and `codex#work` connected. The
            // disconnect now removes every record of the agent; the fixtures' last step recorded
            // the old behaviour, so it is checked against the fixed one instead.
            if step["step"]["op"] == "disconnect" && name.ends_with("-account.json") {
                assert!(error.is_none(), "{at}: {error:?}");
                let removed = result["removed"].as_array().map_or(0, Vec::len);
                assert!(removed > 0, "{at}: nothing was removed: {result}");
                assert!(
                    manifest(&sb)["planners"]
                        .as_object()
                        .is_none_or(|p| p.is_empty()),
                    "{at}: a record is left"
                );
                continue;
            }
            let want_error = step.get("error").map(|e| {
                (
                    e["code"].as_str().unwrap_or_default(),
                    e["message"].as_str().unwrap_or_default(),
                )
            });
            match (&error, want_error) {
                (None, None) => {}
                (Some((got_code, got)), Some((want_code, want))) => {
                    if got_code != want_code {
                        failures.push(format!("{at}: error code {got_code} != {want_code}"));
                    }
                    let got = stamp(&got.replace(&home, "$HOME"));
                    // The parser's own words may differ after the path; the path and the verb must not.
                    let head = |s: &str| s.split(": ").next().unwrap_or_default().to_string();
                    if head(&got) != head(want) {
                        failures.push(format!("{at}: error {got:?} != {want:?}"));
                    }
                }
                (got, want) => failures.push(format!("{at}: error {got:?} != {want:?}")),
            }
            if step["step"]["op"] != "edit" && error.is_none() {
                let got = norm(&result, &home);
                let want = &step["result"];
                if got != *want {
                    failures.push(format!("{at}: result\n  got  {got}\n  want {want}"));
                }
            }
            let got_calls = calls(&sb);
            let want_calls: Vec<String> = step["calls"]
                .as_array()
                .expect("calls")
                .iter()
                .map(|c| c.as_str().expect("c").to_string())
                .collect();
            let fresh = &got_calls[seen.min(got_calls.len())..];
            if fresh != &want_calls[..] {
                failures.push(format!("{at}: calls {fresh:?} != {want_calls:?}"));
            }
            seen = got_calls.len();
            let (t, m) = (tree(&sb), manifest(&sb));
            if t != step["tree"] {
                failures.push(format!("{at}: tree differs\n{}", diff(&t, &step["tree"])));
            }
            if m != step["manifest"] {
                failures.push(format!(
                    "{at}: manifest differs\n{}",
                    diff(&m, &step["manifest"])
                ));
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

fn clip(value: Option<&Value>, n: usize) -> String {
    value.map_or("-".into(), |v| v.to_string().chars().take(n).collect())
}

/// The first few places two documents differ.
fn diff(got: &Value, want: &Value) -> String {
    fn walk(path: &str, a: &Value, b: &Value, out: &mut Vec<String>) {
        if out.len() >= 6 || a == b {
            return;
        }
        match (a, b) {
            (Value::Object(x), Value::Object(y)) => {
                let keys: BTreeMap<&String, ()> =
                    x.keys().chain(y.keys()).map(|k| (k, ())).collect();
                for k in keys.keys() {
                    match (x.get(*k), y.get(*k)) {
                        (Some(l), Some(r)) => walk(&format!("{path}/{k}"), l, r, out),
                        (l, r) => out.push(format!(
                            "{path}/{k}: got {} want {}",
                            clip(l, 160),
                            clip(r, 160)
                        )),
                    }
                }
            }
            (Value::Array(x), Value::Array(y)) if x.len() == y.len() => {
                for (i, (l, r)) in x.iter().zip(y).enumerate() {
                    walk(&format!("{path}[{i}]"), l, r, out);
                }
            }
            _ => out.push(format!(
                "{path}: got {} want {}",
                clip(Some(a), 300),
                clip(Some(b), 300)
            )),
        }
    }
    let mut out = Vec::new();
    walk("", got, want, &mut out);
    out.join("\n")
}
