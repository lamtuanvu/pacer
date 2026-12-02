//! Native `strategy` (`src/commands/plan7.ts`). Fully op-backed: each subcommand
//! calls the corresponding `strategy.*` op through the service and renders the
//! result as pretty JSON, matching the TypeScript command. Refusals and the
//! `--allow-active`/`--overwrite` error rewrites are ported locally.

use super::{Env, connect};
use crate::{client::ConnectOpts, output::CmdResult};
use serde_json::{Value, json};

/// `parseStrategyArgs` (`src/commands/plan7.ts:5-15`).
struct StrategyArgs {
    pos: Vec<String>,
    from: String,
    set: Vec<(String, Value)>,
    unset: Vec<String>,
    reason: String,
    agent: Option<String>,
    brief: Option<String>,
    overwrite: bool,
    active_ok: bool,
}

impl StrategyArgs {
    fn parse(args: &[String]) -> Result<Self, String> {
        let mut pos = Vec::new();
        let mut opts = std::collections::HashMap::new();
        let mut set = Vec::new();
        let mut unset = Vec::new();
        let mut overwrite = false;
        let mut active_ok = false;
        let mut i = 0;
        while i < args.len() {
            let arg = &args[i];
            if !arg.starts_with("--") {
                pos.push(arg.clone());
                i += 1;
                continue;
            }
            match arg.as_str() {
                "--allow-active" => {
                    active_ok = true;
                    i += 1;
                }
                "--overwrite" => {
                    overwrite = true;
                    i += 1;
                }
                "--from" | "--set" | "--unset" | "--reason" | "--agent" | "--brief" => {
                    let value = args.get(i + 1).cloned();
                    match value {
                        Some(v) if !v.starts_with("--") => {
                            if arg == "--set" {
                                let at = v.find('=');
                                let Some(at) = at else {
                                    return Err("--set requires k=v".to_string());
                                };
                                if at < 1 {
                                    return Err("--set requires k=v".to_string());
                                }
                                let key = v[..at].to_string();
                                let yaml = &v[at + 1..];
                                set.push((key, parse_yaml_scalar(yaml)));
                            } else if arg == "--unset" {
                                unset.push(v);
                            } else {
                                opts.insert(arg.clone(), v);
                            }
                            i += 2;
                        }
                        _ => return Err(format!("{arg} requires a value")),
                    }
                }
                other => return Err(format!("unknown option {other}")),
            }
        }
        let from = opts.get("--from").cloned().unwrap_or_else(|| "default".to_string());
        let reason = opts.get("--reason").cloned().unwrap_or_default();
        let agent = opts.get("--agent").cloned();
        let brief = opts.get("--brief").cloned();
        Ok(StrategyArgs {
            pos,
            from,
            set,
            unset,
            reason,
            agent,
            brief,
            overwrite,
            active_ok,
        })
    }
}

pub fn strategy(args: &[String], env: &Env) -> CmdResult {
    let parsed = match StrategyArgs::parse(args) {
        Ok(p) => p,
        Err(e) => return CmdResult::fail(2, format!("pacer strategy: {e}")),
    };
    let [cmd, name] = [parsed.pos.first().map(String::as_str), parsed.pos.get(1).map(String::as_str)];
    let client = match connect(env, ConnectOpts::default()) {
        Ok(c) => c,
        Err(e) => return CmdResult::fail(2, format!("pacer strategy: {}", e.message)),
    };
    let result: Result<Value, String> = (|| {
        let call = |op: &str, params: Value| -> Result<Value, String> {
            client.call(op, params).map_err(|e| e.message)
        };
        let mut set_map = serde_json::Map::new();
        for (k, v) in &parsed.set {
            set_map.insert(k.clone(), v.clone());
        }
        let draft = json!({
            "from": parsed.from,
            "set": Value::Object(set_map),
            "unset": parsed.unset,
        });
        match cmd {
            Some("list") => call("strategy.list", json!({})),
            Some("show") => call("strategy.show", json!({ "name": name.unwrap_or("") })),
            Some("preview") => call("strategy.preview", json!({ "draft": draft })),
            Some("save") => call(
                "strategy.save",
                json!({
                    "name": name.unwrap_or(""),
                    "draft": draft,
                    "reason": parsed.reason,
                    "overwrite": parsed.overwrite,
                    "activeOk": parsed.active_ok,
                }),
            ),
            Some("use") => call("strategy.use", json!({ "name": name.unwrap_or("") })),
            Some("rm") => call("strategy.remove", json!({ "name": name.unwrap_or("") })),
            Some("build") => call(
                "strategy.build",
                json!({
                    "agent": parsed.agent,
                    "from": parsed.from,
                    "brief": parsed.brief,
                }),
            ),
            _ => Err(
                "usage: pacer strategy list|show <name>|preview --from <name> --set k=v|save <name> --from <name> --set k=v --reason <text>|use <name>|rm <name>|build"
                    .to_string(),
            ),
        }
    })();
    let result = match result {
        Ok(r) => r,
        Err(e) => return CmdResult::fail(2, rewrite(&e)),
    };
    let code = if cmd == Some("preview") && !result.get("ok").and_then(Value::as_bool).unwrap_or(false) {
        2
    } else {
        0
    };
    CmdResult {
        code,
        out: serde_json::to_string_pretty(&result).unwrap_or_default(),
        err: String::new(),
        keep_alive: false,
    }
}

fn rewrite(msg: &str) -> String {
    format!(
        "pacer strategy: {}",
        msg.replace("overwrite:true", "--overwrite")
            .replace("activeOk:true", "--allow-active")
    )
}

/// Minimal YAML scalar parser for `--set k=v` values, matching `Bun.YAML.parse`
/// for the scalar cases the strategy addresses exercise (null, booleans,
/// numbers, strings). Structured values in settings are a string repr and are
/// passed through unchanged when not one of these forms.
fn parse_yaml_scalar(raw: &str) -> Value {
    let t = raw.trim();
    match t {
        "~" | "null" | "Null" | "NULL" => return Value::Null,
        "true" | "True" | "TRUE" => return Value::Bool(true),
        "false" | "False" | "FALSE" => return Value::Bool(false),
        _ => {}
    }
    if let Ok(n) = t.parse::<i64>() {
        return json!(n);
    }
    if let Ok(f) = t.parse::<f64>() {
        if t.contains('.') || t.contains('e') || t.contains('E') {
            return json!(f);
        }
    }
    // Same bare-string semantics as YAML for everything else.
    Value::String(t.to_string())
}