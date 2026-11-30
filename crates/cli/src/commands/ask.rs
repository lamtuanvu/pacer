//! Native `pacer ask` (`src/commands/ask.ts:1-64`, `src/cli.ts:631-687`).

use super::{Env, tasks};
use crate::output::CmdResult;
use serde_json::json;

pub fn ask(args: &[String], env: &Env) -> CmdResult {
    let structured = args.iter().any(|arg| {
        ["--type", "--option", "--recommend", "--blocks", "--artifact", "--step", "--attempt"]
            .iter()
            .any(|flag| arg == flag || arg.starts_with(&format!("{flag}=")))
    });
    if structured {
        let mut params = json!({});
        let mut words = Vec::new();
        let mut i = 0;
        while i < args.len() {
            let arg = &args[i];
            if arg == "--type" || arg.starts_with("--type=") {
                params["answerType"] = json!(take_value(arg, "--type", args, &mut i));
            } else if arg == "--option" || arg.starts_with("--option=") {
                let value = take_value(arg, "--option", args, &mut i);
                params["options"].as_array_mut().map(|a| a.push(json!({"value": value})));
            } else if arg == "--recommend" || arg.starts_with("--recommend=") {
                params["recommended"] = json!(take_value(arg, "--recommend", args, &mut i));
            } else if arg == "--blocks" || arg.starts_with("--blocks=") {
                params["blocks"] = json!(take_value(arg, "--blocks", args, &mut i));
            } else if arg == "--scope" || arg.starts_with("--scope=") {
            } else if arg == "--json" {
            } else if arg.starts_with("--") {
                return CmdResult::fail(2, format!("pacer: unknown option {arg}"));
            } else {
                words.push(arg.clone());
            }
            i += 1;
        }
        if words.len() != 1 {
            return CmdResult::fail(2, "pacer: usage: pacer ask --type <kind> [--option ...] [--recommend] [--blocks] [--artifact] [--step] [--attempt] \"<text>\"");
        }
        params["text"] = json!(words[0]);
        return tasks::call("question.ask", params, env);
    }
    let words: Vec<&String> = args.iter().filter(|arg| arg.as_str() != "--json").collect();
    if words.len() != 1 {
        return CmdResult::fail(2, "pacer: usage: pacer ask \"<question>\" [--scope dispatch|task:<id>|repo:<path>] [--json]");
    }
    let result = tasks::call(
        "assistant.ask",
        json!({"text": words[0], "scope": {"kind": "dispatch", "days": 7}}),
        env,
    );
    if result.code != 0 {
        return result;
    }
    let turn_id = serde_json::from_str::<serde_json::Value>(&result.out)
        .ok()
        .and_then(|value| value.get("turnId").cloned())
        .unwrap_or(json!(null));
    tasks::call("assistant.turn", json!({"turnId": turn_id}), env)
}

fn take_value<'a>(arg: &'a str, flag: &str, args: &'a [String], i: &mut usize) -> &'a str {
    if let Some(inline) = arg.strip_prefix(&format!("{flag}=")) {
        return inline;
    }
    *i += 1;
    args.get(*i).map(String::as_str).unwrap_or_default()
}
