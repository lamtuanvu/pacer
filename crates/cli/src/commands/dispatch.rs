//! Native `dispatch` (`src/commands/dispatch.ts:9-104`).
//!
//! The TypeScript parser and op sequence are ported exactly: `command_args`
//! rejects duplicates and flag-shaped values, and review/retry/answer read a
//! missing `expect_rev` from `dispatch.tree`.

use super::{Env, connect};
use crate::{
    args::{Flag, Opts, command_args},
    client::{ApiError, Client, ConnectOpts},
    output::CmdResult,
};
use pacer_cli_render::{
    api::pretty_indent,
    dispatch::{preview_text, tree_text},
};
use serde_json::{Map, Value, json};

const USAGE: &str = "usage: pacer dispatch preview|submit|child|list|tree|events|wait|review|retry|answer|stop|dependencies|waive|models|refresh|analytics|enforcement|probe|learning-reset ... [--json]";

const VALUES: &[&str] = &[
    "repo",
    "goal",
    "title",
    "kind",
    "executor",
    "request-id",
    "id",
    "after",
    "timeout",
    "note",
    "expect-rev",
    "min-tier",
    "model",
    "priority",
    "depends-on",
    "dependency",
    "reason",
    "relation",
    "state",
    "before",
    "text",
    "feedback",
    "acceptance",
    "acceptance-timeout-min",
    "context",
    "constraints",
];
const BOOLEANS: &[&str] = &[
    "json",
    "accept",
    "reject",
    "allow-delegation",
    "tools",
    "force",
    "exclude",
];

fn fail(message: impl AsRef<str>) -> CmdResult {
    CmdResult::fail(2, format!("pacer: {}", message.as_ref()))
}

fn api_error(error: &ApiError) -> CmdResult {
    CmdResult::fail(2, format!("pacer: {}", error.message))
}

fn str_flag<'a>(flags: &'a Opts, key: &str) -> Option<&'a str> {
    match flags.get(key) {
        Some(Flag::Value(value)) => Some(value),
        _ => None,
    }
}

fn number_flag(flags: &Opts, key: &str) -> Option<Value> {
    str_flag(flags, key).and_then(|value| {
        value
            .parse::<i64>()
            .map(|number| json!(number))
            .ok()
            .or_else(|| value.parse::<f64>().ok().map(|number| json!(number)))
    })
}

/// `node:path.resolve`: absolute paths pass through; relative ones join cwd.
fn resolve(repo: &str) -> String {
    let path = std::path::Path::new(repo);
    let joined = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| std::path::PathBuf::from("/"))
            .join(path)
    };
    let mut out = String::new();
    for component in joined.components() {
        match component {
            std::path::Component::RootDir => out.push('/'),
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                if let Some(index) = out.rfind('/') {
                    if index > 0 {
                        out.truncate(index);
                    }
                }
            }
            std::path::Component::Normal(part) => {
                if !out.ends_with('/') && !out.is_empty() {
                    out.push('/');
                }
                out.push_str(&part.to_string_lossy());
            }
            std::path::Component::Prefix(_) => {}
        }
    }
    if out.is_empty() { "/".into() } else { out }
}

fn options(flags: &Opts) -> Value {
    let mut options = Map::new();
    if flags.contains("min-tier") || flags.contains("tools") {
        let mut requirements = Map::new();
        if let Some(tier) = str_flag(flags, "min-tier") {
            requirements.insert("minTier".into(), json!(tier));
        }
        if flags.contains("tools") {
            requirements.insert("tools".into(), json!(true));
        }
        options.insert("requirements".into(), Value::Object(requirements));
    }
    if let Some(model) = str_flag(flags, "model") {
        options.insert("model".into(), json!(model));
    }
    if let Some(priority) = number_flag(flags, "priority") {
        options.insert("priority".into(), priority);
    }
    if flags.contains("allow-delegation") {
        options.insert("allowDelegation".into(), json!(true));
    }
    Value::Object(options)
}

fn submit_params(flags: &Opts, sub: &str) -> Value {
    let mut params = Map::new();
    if let Some(goal) = str_flag(flags, "goal") {
        params.insert("goal".into(), json!(goal));
    }
    for (flag, key) in [
        ("title", "title"),
        ("kind", "kind"),
        ("executor", "executor"),
        ("request-id", "requestId"),
        ("acceptance", "acceptance"),
    ] {
        if let Some(value) = str_flag(flags, flag) {
            params.insert(key.into(), json!(value));
        }
    }
    if flags.contains("acceptance-timeout-min") {
        params.insert(
            "acceptance_timeout_min".into(),
            number_flag(flags, "acceptance-timeout-min").unwrap_or_else(|| json!(0)),
        );
    }
    for (flag, key) in [("context", "context"), ("constraints", "constraints")] {
        if let Some(value) = str_flag(flags, flag) {
            params.insert(key.into(), json!(value));
        }
    }
    if sub == "submit" {
        if let Some(repo) = str_flag(flags, "repo") {
            params.insert("repo".into(), json!(resolve(repo)));
        }
    }
    params.insert("options".into(), options(flags));
    Value::Object(params)
}

fn id_params(flags: &Opts, sub: &str) -> Option<(String, Value)> {
    let id = str_flag(flags, "id").unwrap_or_default().to_owned();
    if id.is_empty() {
        return None;
    }
    let mut params = Map::new();
    params.insert("id".into(), json!(&id));
    match sub {
        "events" => {
            params.insert(
                "after".into(),
                number_flag(flags, "after").unwrap_or_else(|| json!(0)),
            );
        }
        "wait" => {
            params.insert(
                "timeout_s".into(),
                number_flag(flags, "timeout").unwrap_or_else(|| json!(600)),
            );
        }
        "stop" => {
            if let Some(rev) = number_flag(flags, "expect-rev") {
                params.insert("expect_rev".into(), rev);
            }
        }
        "review" => {
            if flags.contains("accept") == flags.contains("reject") {
                return None;
            }
            params.insert("accepted".into(), json!(flags.contains("accept")));
            if let Some(note) = str_flag(flags, "note") {
                params.insert("note".into(), json!(note));
            }
            if let Some(rev) = number_flag(flags, "expect-rev") {
                params.insert("expect_rev".into(), rev);
            }
        }
        "retry" | "answer" => {
            let request = str_flag(flags, "request-id")?;
            if sub == "answer" && str_flag(flags, "text").is_none() {
                return None;
            }
            params.insert("requestId".into(), json!(request));
            if let Some(rev) = number_flag(flags, "expect-rev") {
                params.insert("expect_rev".into(), rev);
            }
            let key = if sub == "retry" { "feedback" } else { "text" };
            if let Some(value) = str_flag(flags, key) {
                params.insert(key.into(), json!(value));
            }
        }
        _ => {}
    }
    Some((id, Value::Object(params)))
}

fn call(client: &Client, op: &str, params: Value) -> Result<Value, ApiError> {
    client.call(op, params)
}

pub fn dispatch(args: &[String], env: &Env) -> CmdResult {
    let sub = args.first().map(String::as_str).unwrap_or_default();
    if sub == "preview" {
        return preview(&args[1..], env);
    }
    let tail = args.get(1..).unwrap_or_default();
    let parsed = match command_args(tail, VALUES, BOOLEANS) {
        Ok(parsed) => parsed,
        Err(message) => return fail(message),
    };
    let flags = &parsed.opts;
    if !parsed.pos.is_empty() {
        return fail(USAGE);
    }
    let (op, mut params) = match sub {
        "submit" | "child" => {
            if str_flag(flags, "goal").is_none()
                || (sub == "submit" && str_flag(flags, "repo").is_none())
                || (sub == "child" && str_flag(flags, "request-id").is_none())
            {
                return fail(USAGE);
            }
            let op = if sub == "submit" {
                "dispatch.submit"
            } else {
                "dispatch.child"
            };
            (op.to_owned(), submit_params(flags, sub))
        }
        "tree" | "events" | "wait" | "stop" | "review" | "retry" | "answer" => {
            if str_flag(flags, "id").unwrap_or_default().is_empty() {
                return fail(USAGE);
            }
            if sub == "review" && flags.contains("accept") == flags.contains("reject") {
                return CmdResult::fail(2, "pacer: Choose --accept or --reject");
            }
            let Some((_, params)) = id_params(flags, sub) else {
                return fail(USAGE);
            };
            (format!("dispatch.{sub}"), params)
        }
        "models" | "refresh" | "analytics" => {
            let params = match sub {
                "refresh" => json!({
                    "runner": str_flag(flags, "executor"),
                    "force": flags.contains("force"),
                }),
                "analytics" => {
                    let mut map = Map::new();
                    if let Some(repo) = str_flag(flags, "repo") {
                        map.insert("repo".into(), json!(repo));
                    }
                    if let Some(kind) = str_flag(flags, "kind") {
                        map.insert("kind".into(), json!(kind));
                    }
                    Value::Object(map)
                }
                _ => json!({}),
            };
            (format!("dispatch.{sub}"), params)
        }
        "enforcement" | "probe" => {
            let Some(repo) = str_flag(flags, "repo") else {
                return fail(USAGE);
            };
            if sub == "probe" && str_flag(flags, "executor").is_none() {
                return fail(USAGE);
            }
            let mut map = Map::new();
            map.insert("repo".into(), json!(resolve(repo)));
            if sub == "probe" {
                map.insert(
                    "runner".into(),
                    json!(str_flag(flags, "executor").unwrap_or_default()),
                );
            }
            let op = if sub == "probe" {
                "dispatch.enforcement.probe"
            } else {
                "dispatch.enforcement"
            };
            (op.to_owned(), Value::Object(map))
        }
        "list" => {
            let mut map = Map::new();
            for (flag, key) in [
                ("relation", "relation"),
                ("state", "state"),
                ("before", "before"),
            ] {
                if let Some(value) = str_flag(flags, flag) {
                    map.insert(key.into(), json!(value));
                }
            }
            ("dispatch.list".to_owned(), Value::Object(map))
        }
        "dependencies" => {
            if str_flag(flags, "expect-rev").is_none()
                || str_flag(flags, "id").unwrap_or_default().is_empty()
            {
                return fail(USAGE);
            }
            let depends = str_flag(flags, "depends-on").unwrap_or_default();
            let dependencies: Vec<&str> =
                depends.split(',').filter(|item| !item.is_empty()).collect();
            let params = json!({
                "id": str_flag(flags, "id"),
                "dependencies": dependencies,
                "expect_rev": number_flag(flags, "expect-rev"),
            });
            ("dispatch.dependencies".to_owned(), params)
        }
        "waive" => {
            match (
                str_flag(flags, "id"),
                str_flag(flags, "dependency"),
                str_flag(flags, "reason"),
                str_flag(flags, "expect-rev"),
            ) {
                (Some(id), Some(dependency), Some(reason), Some(_rev)) if !id.is_empty() => (
                    "dispatch.dependencies.waive".to_owned(),
                    json!({
                        "id": id,
                        "dependency": dependency,
                        "reason": reason,
                        "expect_rev": number_flag(flags, "expect-rev"),
                    }),
                ),
                _ => return fail(USAGE),
            }
        }
        "learning-reset" => {
            let Some(repo) = str_flag(flags, "repo") else {
                return fail(USAGE);
            };
            (
                "dispatch.learning.reset".to_owned(),
                json!({"repo": resolve(repo), "excluded": flags.contains("exclude")}),
            )
        }
        _ => return fail(USAGE),
    };
    let client = match connect(env, ConnectOpts::default()) {
        Ok(client) => client,
        Err(error) => return api_error(&error),
    };
    if matches!(sub, "review" | "retry" | "answer") && params.get("expect_rev").is_none() {
        let tree = match call(
            &client,
            "dispatch.tree",
            json!({"id": str_flag(flags, "id")}),
        ) {
            Ok(tree) => tree,
            Err(error) => return api_error(&error),
        };
        let node = tree
            .get("nodes")
            .and_then(Value::as_array)
            .and_then(|nodes| {
                nodes.iter().find(|node| {
                    node.get("taskId").and_then(Value::as_str) == str_flag(flags, "id")
                })
            });
        let Some(node) = node else {
            return fail("Work step is not visible");
        };
        if let Some(map) = params.as_object_mut() {
            map.insert(
                "expect_rev".into(),
                node.get("rev").cloned().unwrap_or(Value::Null),
            );
        }
    }
    if sub == "learning-reset" {
        let repo = params.get("repo").cloned().unwrap_or(Value::Null);
        let analytics = match call(&client, "dispatch.analytics", json!({"repo": repo})) {
            Ok(analytics) => analytics,
            Err(error) => return api_error(&error),
        };
        let revision = analytics
            .get("learningRevision")
            .cloned()
            .unwrap_or(Value::Null);
        if let Some(map) = params.as_object_mut() {
            map.insert("expect_rev".into(), revision);
        }
    }
    let result = match call(&client, &op, params) {
        Ok(result) => result,
        Err(error) => return api_error(&error),
    };
    if sub == "tree" && !flags.contains("json") {
        return CmdResult::ok(tree_text(&result));
    }
    CmdResult::ok(pretty_indent(&result, 2))
}

fn preview(args: &[String], env: &Env) -> CmdResult {
    const PREVIEW_VALUES: &[&str] = &["repo", "goal", "kind", "model", "min-tier"];
    const PREVIEW_BOOLEANS: &[&str] = &["json", "tools"];
    let parsed = match command_args(args, PREVIEW_VALUES, PREVIEW_BOOLEANS) {
        Ok(parsed) => parsed,
        Err(message) => return fail(message),
    };
    let flags = &parsed.opts;
    if !parsed.pos.is_empty()
        || str_flag(flags, "repo").is_none()
        || str_flag(flags, "goal").is_none()
    {
        return fail(USAGE);
    }
    let repo = str_flag(flags, "repo").unwrap_or_default();
    let repo = if repo == "." || repo.starts_with("./") || repo.starts_with("../") {
        resolve(repo)
    } else {
        repo.to_owned()
    };
    let mut input = Map::new();
    input.insert("repo".into(), json!(repo));
    input.insert("goal".into(), json!(str_flag(flags, "goal")));
    if let Some(kind) = str_flag(flags, "kind") {
        input.insert("kind".into(), json!(kind));
    }
    if let Some(model) = str_flag(flags, "model") {
        input.insert("model".into(), json!(model));
    }
    let mut requirements = Map::new();
    if let Some(tier) = str_flag(flags, "min-tier") {
        requirements.insert("minTier".into(), json!(tier));
    }
    if flags.contains("tools") {
        requirements.insert("tools".into(), json!(true));
    }
    input.insert("requirements".into(), Value::Object(requirements));
    let client = match connect(env, ConnectOpts::default()) {
        Ok(client) => client,
        Err(error) => return api_error(&error),
    };
    let result = match call(&client, "dispatch.preview", Value::Object(input)) {
        Ok(result) => result,
        Err(error) => return api_error(&error),
    };
    if flags.contains("json") {
        CmdResult::ok(pretty_indent(&result, 2))
    } else {
        CmdResult::ok(preview_text(&result))
    }
}
