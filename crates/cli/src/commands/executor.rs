//! Native `executor list|set|block|unblock|models` (`src/executors/command.ts:15-58`).

use super::{Env, tasks};
use crate::output::CmdResult;
use serde_json::json;

const USAGE: &str = "usage: pacer executor block <id> [--for <duration>] [--reason <text>] | unblock <id> | list";
const MODELS_USAGE: &str = "usage: pacer executor models <id> [--default <m>] [--allow <m>:<tier>] [--remove <m>]";

pub fn executor(args: &[String], env: &Env) -> CmdResult {
    if args.first().map(String::as_str) == Some("models") {
        return models(&args[1..], env);
    }
    let action = args.first().map(String::as_str).unwrap_or_default();
    let Some(id) = args.get(1) else {
        if action == "list" {
            return tasks::call("runner.list", json!({}), env);
        }
        return CmdResult::fail(2, format!("pacer: {USAGE}"));
    };
    let flags = &args[2..];
    match action {
        "set" => {
            let mut options = json!({});
            let mut i = 0;
            while i < flags.len() {
                let key = flags[i].as_str();
                let Some(value) = flags.get(i + 1) else {
                    return CmdResult::fail(2, "pacer: missing value for ".to_owned() + key);
                };
                match key {
                    "--enabled" => {
                        if value != "true" && value != "false" {
                            return CmdResult::fail(2, "pacer: --enabled must be true or false");
                        }
                        options["enabled"] = json!(value == "true");
                    }
                    "--model" => options["model"] = json!(value),
                    "--max-tasks" => options["max_tasks"] = json!(value),
                    "--rank" => options["rank"] = json!(value),
                    _ => return CmdResult::fail(2, format!("pacer: unknown option {key}")),
                }
                i += 2;
            }
            options["id"] = json!(id);
            tasks::call("runner.set", options, env)
        }
        "block" => {
            let mut params = json!({"id": id});
            let mut i = 0;
            while i < flags.len() {
                let key = flags[i].as_str();
                if !["--for", "--reason"].contains(&key) || flags.get(i + 1).is_none() {
                    return CmdResult::fail(2, format!("pacer: unknown or incomplete option {key}"));
                }
                params[key.trim_start_matches("--")] = json!(flags[i + 1]);
                i += 2;
            }
            tasks::call("runner.block", params, env)
        }
        "unblock" => tasks::call("runner.unblock", json!({"id": id}), env),
        _ => CmdResult::fail(2, format!("pacer: {USAGE}")),
    }
}

fn models(args: &[String], env: &Env) -> CmdResult {
    let Some(id) = args.first() else {
        return CmdResult::fail(2, format!("pacer: {MODELS_USAGE}"));
    };
    if args.len() == 1 {
        return tasks::call("runner.models.get", json!({"id": id}), env);
    }
    let mut params = json!({"id": id, "models": []});
    let mut i = 1;
    while i < args.len() {
        let key = args[i].as_str();
        let Some(value) = args.get(i + 1) else {
            return CmdResult::fail(2, format!("pacer: missing value for {key}"));
        };
        match key {
            "--default" => {
                params["default"] = json!(value);
            }
            "--allow" => {
                if let Some(object) = params["models"].as_array_mut() {
                    object.push(json!({"id": value, "tier": "unknown"}));
                }
            }
            "--remove" => {}
            _ => return CmdResult::fail(2, format!("pacer: unknown option {key}")),
        }
        i += 2;
    }
    tasks::call("runner.models.set", params, env)
}
