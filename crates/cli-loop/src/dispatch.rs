//! The `pacer dispatch` family: `preview`, `submit`, `child`, `list`, `tree`, `events`, `wait`,
//! `review`, `retry`, `answer`, `stop`, `dependencies`, `waive`, `models`, `refresh`,
//! `analytics`, `enforcement`, `probe` and `learning-reset`. Each calls the `dispatch.*`
//! operation the TypeScript command called and prints the result as `JSON.stringify(result,
//! null, 2)`; `preview` and `tree` have a text form.
//!
//! The row takes its arguments raw: the TypeScript command parsed them itself (`commandArgs`),
//! with its own words for a duplicate, an unknown or a valueless option, and every failure, a
//! usage error included, was `pacer: <message>` with exit 2.
use crate::common::{stringify, text};
use crate::dispatch_text::{preview_text, tree_text};
use crate::lifecycle::{gate, needs_front_door, not_running, number, resolve};
use crate::{error::CliError, invocation::Invocation, table::Arg};
use pacer_foundation::api::Code;
use serde_json::{Map, Value, json};

/// What a command says when the operation needs the running service (a bridge or a front door
/// only it holds): `service_not_running`, as the other lifecycle verbs do.
fn map(what: String) -> impl Fn(CliError) -> CliError {
    move |error| {
        if needs_front_door(&error)
            || (error.code == Code::Unavailable && error.message.contains("bridge"))
        {
            not_running(&what)
        } else {
            error
        }
    }
}

const USAGE: &str = "usage: pacer dispatch preview|submit|child|list|tree|events|wait|review|retry|answer|stop|dependencies|waive|models|refresh|analytics|enforcement|probe|learning-reset ... [--json]";

pub const ARGS: &[Arg] = &[Arg {
    variadic: true,
    ..Arg::optional("words", "a subcommand and its options")
}];

const VALUES: [&str; 26] = [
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
const BOOLEANS: [&str; 7] = [
    "json",
    "accept",
    "reject",
    "allow-delegation",
    "tools",
    "force",
    "exclude",
];
const PREVIEW_VALUES: [&str; 5] = ["repo", "goal", "kind", "model", "min-tier"];
const PREVIEW_BOOLEANS: [&str; 2] = ["json", "tools"];

/// `commandArgs`: positionals and options. A value is the next word when it is not empty and
/// does not start with `--`.
struct Words {
    pos: Vec<String>,
    flags: Vec<(String, Option<String>)>,
}

impl Words {
    fn get(&self, name: &str) -> Option<&str> {
        self.flags
            .iter()
            .find(|(k, _)| k == name)
            .and_then(|(_, v)| v.as_deref())
    }
    fn has(&self, name: &str) -> bool {
        self.flags.iter().any(|(k, _)| k == name)
    }
}

fn command_args(args: &[String], values: &[&str], booleans: &[&str]) -> Result<Words, CliError> {
    let mut words = Words {
        pos: Vec::new(),
        flags: Vec::new(),
    };
    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        i += 1;
        let Some(key) = a.strip_prefix("--") else {
            words.pos.push(a.clone());
            continue;
        };
        if words.has(key) {
            return Err(CliError::invalid(format!("duplicate option: {a}")));
        }
        if booleans.contains(&key) {
            words.flags.push((key.to_owned(), None));
        } else if values.contains(&key)
            && let Some(next) = args
                .get(i)
                .filter(|n| !n.is_empty() && !n.starts_with("--"))
        {
            i += 1;
            words.flags.push((key.to_owned(), Some(next.clone())));
        } else {
            return Err(CliError::invalid(format!(
                "unknown option or missing value: {a}"
            )));
        }
    }
    Ok(words)
}

fn usage() -> CliError {
    CliError::invalid(USAGE)
}

/// The operation a `dispatch` command calls and its parameters.
struct Plan {
    op: &'static str,
    params: Map<String, Value>,
}

fn put(params: &mut Map<String, Value>, key: &str, value: Option<&str>) {
    if let Some(value) = value {
        params.insert(key.into(), json!(value));
    }
}

fn abs(path: &str) -> String {
    resolve(path).to_string_lossy().into_owned()
}

/// `Number(flag)` when the flag is given.
fn put_number(
    params: &mut Map<String, Value>,
    key: &str,
    path: &str,
    value: Option<&str>,
) -> Result<(), CliError> {
    if let Some(value) = value {
        params.insert(key.into(), number(path, value)?);
    }
    Ok(())
}

/// The work options the flags describe.
fn options(flags: &Words) -> Result<Value, CliError> {
    let mut opt = Map::new();
    if flags.get("min-tier").is_some() || flags.has("tools") {
        let mut requirements = Map::new();
        put(&mut requirements, "minTier", flags.get("min-tier"));
        if flags.has("tools") {
            requirements.insert("tools".into(), json!(true));
        }
        opt.insert("requirements".into(), Value::Object(requirements));
    }
    put(&mut opt, "model", flags.get("model"));
    put_number(
        &mut opt,
        "priority",
        "options.priority",
        flags.get("priority"),
    )?;
    if flags.has("allow-delegation") {
        opt.insert("allowDelegation".into(), json!(true));
    }
    Ok(Value::Object(opt))
}

fn plan(sub: &str, flags: &Words) -> Result<Plan, CliError> {
    let id = flags.get("id").unwrap_or("");
    let mut params = Map::new();
    let op = match sub {
        "submit" | "child" => {
            if flags.get("goal").is_none()
                || sub == "submit" && flags.get("repo").is_none()
                || sub == "child" && flags.get("request-id").is_none()
            {
                return Err(usage());
            }
            for (key, flag) in [
                ("goal", "goal"),
                ("title", "title"),
                ("kind", "kind"),
                ("executor", "executor"),
                ("requestId", "request-id"),
                ("acceptance", "acceptance"),
            ] {
                put(&mut params, key, flags.get(flag));
            }
            put_number(
                &mut params,
                "acceptance_timeout_min",
                "acceptance_timeout_min",
                flags.get("acceptance-timeout-min"),
            )?;
            put(&mut params, "context", flags.get("context"));
            put(&mut params, "constraints", flags.get("constraints"));
            if sub == "submit" {
                params.insert("repo".into(), json!(abs(flags.get("repo").unwrap_or(""))));
            }
            params.insert("options".into(), options(flags)?);
            if sub == "submit" {
                "dispatch.submit"
            } else {
                "dispatch.child"
            }
        }
        "tree" | "events" | "wait" | "stop" | "review" | "retry" | "answer" => {
            if id.is_empty() {
                return Err(usage());
            }
            params.insert("id".into(), json!(id));
            match sub {
                "events" => match flags.get("after") {
                    Some(after) => {
                        params.insert("after".into(), number("after", after)?);
                    }
                    None => {
                        params.insert("after".into(), json!(0));
                    }
                },
                "wait" => match flags.get("timeout") {
                    Some(timeout) => {
                        params.insert("timeout_s".into(), number("timeout_s", timeout)?);
                    }
                    None => {
                        params.insert("timeout_s".into(), json!(600));
                    }
                },
                "stop" => put_number(
                    &mut params,
                    "expect_rev",
                    "expect_rev",
                    flags.get("expect-rev"),
                )?,
                "review" => {
                    if flags.has("accept") == flags.has("reject") {
                        return Err(CliError::invalid("Choose --accept or --reject"));
                    }
                    params.insert("accepted".into(), json!(flags.has("accept")));
                    put(&mut params, "note", flags.get("note"));
                    put_number(
                        &mut params,
                        "expect_rev",
                        "expect_rev",
                        flags.get("expect-rev"),
                    )?;
                }
                "retry" | "answer" => {
                    if flags.get("request-id").is_none()
                        || sub == "answer" && flags.get("text").is_none()
                    {
                        return Err(usage());
                    }
                    put(&mut params, "requestId", flags.get("request-id"));
                    put_number(
                        &mut params,
                        "expect_rev",
                        "expect_rev",
                        flags.get("expect-rev"),
                    )?;
                    if sub == "retry" {
                        put(&mut params, "feedback", flags.get("feedback"));
                    } else {
                        put(&mut params, "text", flags.get("text"));
                    }
                }
                _ => {}
            }
            match sub {
                "tree" => "dispatch.tree",
                "events" => "dispatch.events",
                "wait" => "dispatch.wait",
                "stop" => "dispatch.stop",
                "review" => "dispatch.review",
                "retry" => "dispatch.retry",
                _ => "dispatch.answer",
            }
        }
        "models" => "dispatch.models",
        "refresh" => {
            put(&mut params, "runner", flags.get("executor"));
            params.insert("force".into(), json!(flags.has("force")));
            "dispatch.refresh"
        }
        "analytics" => {
            put(&mut params, "repo", flags.get("repo"));
            put(&mut params, "kind", flags.get("kind"));
            "dispatch.analytics"
        }
        "enforcement" | "probe" => {
            if flags.get("repo").is_none() || sub == "probe" && flags.get("executor").is_none() {
                return Err(usage());
            }
            params.insert("repo".into(), json!(abs(flags.get("repo").unwrap_or(""))));
            if sub == "probe" {
                put(&mut params, "runner", flags.get("executor"));
                "dispatch.enforcement.probe"
            } else {
                "dispatch.enforcement"
            }
        }
        "list" => {
            put(&mut params, "relation", flags.get("relation"));
            put(&mut params, "state", flags.get("state"));
            put(&mut params, "before", flags.get("before"));
            "dispatch.list"
        }
        "dependencies" => {
            if id.is_empty() || flags.get("expect-rev").is_none() {
                return Err(usage());
            }
            params.insert("id".into(), json!(id));
            let ids: Vec<&str> = flags
                .get("depends-on")
                .unwrap_or("")
                .split(',')
                .filter(|s| !s.is_empty())
                .collect();
            params.insert("dependencies".into(), json!(ids));
            put_number(
                &mut params,
                "expect_rev",
                "expect_rev",
                flags.get("expect-rev"),
            )?;
            "dispatch.dependencies"
        }
        "waive" => {
            if id.is_empty()
                || flags.get("dependency").is_none()
                || flags.get("reason").is_none()
                || flags.get("expect-rev").is_none()
            {
                return Err(usage());
            }
            params.insert("id".into(), json!(id));
            put(&mut params, "dependency", flags.get("dependency"));
            put(&mut params, "reason", flags.get("reason"));
            put_number(
                &mut params,
                "expect_rev",
                "expect_rev",
                flags.get("expect-rev"),
            )?;
            "dispatch.dependencies.waive"
        }
        "learning-reset" => {
            if flags.get("repo").is_none() {
                return Err(usage());
            }
            params.insert("repo".into(), json!(abs(flags.get("repo").unwrap_or(""))));
            params.insert("excluded".into(), json!(flags.has("exclude")));
            "dispatch.learning.reset"
        }
        _ => return Err(usage()),
    };
    Ok(Plan { op, params })
}

fn preview(inv: &mut Invocation<'_>, args: &[String]) -> Result<i32, CliError> {
    let words = command_args(args, &PREVIEW_VALUES, &PREVIEW_BOOLEANS)?;
    let (Some(repo), Some(goal)) = (words.get("repo"), words.get("goal")) else {
        return Err(usage());
    };
    if !words.pos.is_empty() {
        return Err(usage());
    }
    let repo = if repo == "." || repo.starts_with("./") || repo.starts_with("../") {
        abs(repo)
    } else {
        repo.to_owned()
    };
    let mut params = Map::new();
    params.insert("repo".into(), json!(repo));
    params.insert("goal".into(), json!(goal));
    put(&mut params, "kind", words.get("kind"));
    put(&mut params, "model", words.get("model"));
    let mut requirements = Map::new();
    put(&mut requirements, "minTier", words.get("min-tier"));
    if words.has("tools") {
        requirements.insert("tools".into(), json!(true));
    }
    params.insert("requirements".into(), Value::Object(requirements));
    gate(inv, "dispatch.preview", &params)?;
    let result = inv
        .call("dispatch.preview", Value::Object(params))
        .map_err(map("dispatch preview".into()))?;
    if words.has("json") {
        inv.io.line(&stringify(&result, Some(2)));
    } else {
        inv.io.line(&preview_text(&result));
    }
    Ok(0)
}

/// The revision of a work step the caller can see, for the commands that need one.
fn visible_rev(inv: &mut Invocation<'_>, id: &str) -> Result<Value, CliError> {
    let tree = inv
        .call("dispatch.tree", json!({"id": id}))
        .map_err(map("dispatch".into()))?;
    tree["nodes"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|node| text(&node["taskId"]) == id)
        .map(|node| node["rev"].clone())
        .ok_or_else(|| CliError::invalid("Work step is not visible"))
}

pub fn dispatch(inv: &mut Invocation<'_>) -> Result<i32, CliError> {
    let args = inv.args.positionals.clone();
    let sub = args.first().map_or("", String::as_str);
    if sub == "preview" {
        return preview(inv, &args[1..]);
    }
    let words = command_args(args.get(1..).unwrap_or(&[]), &VALUES, &BOOLEANS)?;
    if !words.pos.is_empty() {
        return Err(usage());
    }
    let Plan { op, mut params } = plan(sub, &words)?;
    gate(inv, op, &params)?;
    if matches!(sub, "review" | "retry" | "answer") && !params.contains_key("expect_rev") {
        let id = text(&params["id"]).to_owned();
        let rev = visible_rev(inv, &id)?;
        params.insert("expect_rev".into(), rev);
    }
    if sub == "learning-reset" {
        let analytics = inv
            .call("dispatch.analytics", json!({"repo": params["repo"]}))
            .map_err(map("dispatch learning-reset".into()))?;
        params.insert("expect_rev".into(), analytics["learningRevision"].clone());
    }
    let result = inv
        .call(op, Value::Object(params))
        .map_err(map(format!("dispatch {sub}")))?;
    if sub == "tree" && !words.has("json") {
        inv.io.line(&tree_text(&result));
    } else {
        inv.io.line(&stringify(&result, Some(2)));
    }
    Ok(0)
}

#[cfg(test)]
#[path = "dispatch_tests.rs"]
mod tests;
