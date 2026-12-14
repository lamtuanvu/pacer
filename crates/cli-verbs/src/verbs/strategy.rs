//! `pacer use`, `pacer strategy ...` and `pacer project strategy ...`. They call the strategy
//! operations (`strategy.*`, `project.strategy.*`), which read and write the same files the
//! TypeScript CLI touched in process.
use crate::{
    error::CliError,
    invocation::Invocation,
    table::{Arg, Flag},
};
use serde_json::{Map, Value, json};

pub const NAME_ARG: &[Arg] = &[Arg::required(
    "name",
    "strategy name (\"default\" is strategy.yaml)",
)];

pub const USE_ARG: &[Arg] = &[Arg::required(
    "strategy",
    "strategy name (\"default\" is strategy.yaml)",
)];

const FROM: Flag = Flag::valued(
    "from",
    "<name>",
    "start from this strategy (default: default)",
);
const SET: Flag = Flag::valued("set", "<key=value>", "set a field; the value is YAML").repeated();
const UNSET: Flag = Flag::valued("unset", "<key>", "remove a field").repeated();

pub const PREVIEW_FLAGS: &[Flag] = &[FROM, SET, UNSET];
pub const SAVE_FLAGS: &[Flag] = &[
    FROM,
    SET,
    UNSET,
    Flag::valued("reason", "<text>", "why the strategy changes"),
    Flag::boolean("overwrite", "replace a strategy that already exists"),
];

pub const REPO: Flag = Flag::valued("repo", "<path-or-key>", "repository checkout or its key");
const REPO_REQUIRED: Flag = required(REPO);
const JSON: Flag = Flag::boolean("json", "print the JSON the operation returned");

const fn required(mut flag: Flag) -> Flag {
    flag.required = true;
    flag
}

pub const PROJECT_LIST_FLAGS: &[Flag] = &[JSON];
pub const PROJECT_SHOW_FLAGS: &[Flag] = &[REPO_REQUIRED, JSON];
pub const PROJECT_SET_FLAGS: &[Flag] = &[
    REPO_REQUIRED,
    required(Flag::valued(
        "executors",
        "<id,id>",
        "executor ids in order, comma separated",
    )),
    JSON,
];

fn pretty(inv: &mut Invocation<'_>, value: &Value) {
    let text = serde_json::to_string_pretty(value).unwrap_or_default();
    inv.io.line(&text);
}

/// The operation's own wording points at `overwrite:true` and `activeOk:true`; the command line
/// spells the first as a flag and has no flag for the second (see the build report).
fn flag_words(error: CliError) -> CliError {
    let mut error = error;
    error.message = error
        .message
        .replace("overwrite:true", "--overwrite")
        .replace(
            "use activeOk:true to approve",
            "switch to another strategy first (pacer use <name>)",
        );
    error
}

fn draft(inv: &Invocation<'_>) -> Result<Value, CliError> {
    let mut set = Map::new();
    for assignment in inv.args.all("set") {
        let at = assignment.find('=').filter(|at| *at >= 1);
        let Some(at) = at else {
            return Err(CliError::invalid("--set requires k=v"));
        };
        let value = pacer_config::doc::parse_value(&assignment[at + 1..])
            .map_err(|e| CliError::invalid(e.to_string()))?;
        set.insert(assignment[..at].to_owned(), value);
    }
    let unset: Vec<&str> = inv.args.all("unset");
    Ok(json!({
        "from": inv.args.flag("from").unwrap_or("default"),
        "set": set,
        "unset": unset,
    }))
}

pub fn use_strategy(inv: &mut Invocation<'_>) -> Result<i32, CliError> {
    let name = inv.args.pos(0).unwrap_or_default().to_owned();
    let result = inv.call("strategy.use", json!({"name": name}))?;
    let path = result["path"].as_str().unwrap_or_default();
    inv.io.line(&format!("active strategy: {name} ({path})"));
    Ok(0)
}

/// `pacer strategy use <name>` printed the JSON `{name, path}` in TypeScript; only `pacer use`
/// printed the `active strategy:` line.
pub fn strategy_use(inv: &mut Invocation<'_>) -> Result<i32, CliError> {
    let name = inv.args.pos(0).unwrap_or_default().to_owned();
    let result = inv
        .call("strategy.use", json!({"name": name}))
        .map_err(flag_words)?;
    pretty(inv, &json!({"name": name, "path": result["path"]}));
    Ok(0)
}

pub fn list(inv: &mut Invocation<'_>) -> Result<i32, CliError> {
    let result = inv.call("strategy.list", json!({})).map_err(flag_words)?;
    pretty(inv, &result);
    Ok(0)
}

pub fn show(inv: &mut Invocation<'_>) -> Result<i32, CliError> {
    let name = inv.args.pos(0).unwrap_or_default().to_owned();
    let result = inv
        .call("strategy.show", json!({"name": name}))
        .map_err(flag_words)?;
    pretty(inv, &result);
    Ok(0)
}

/// A draft that does not validate still prints the report; the exit code says it failed.
pub fn preview(inv: &mut Invocation<'_>) -> Result<i32, CliError> {
    let draft = draft(inv)?;
    let result = inv
        .call("strategy.preview", json!({"draft": draft}))
        .map_err(flag_words)?;
    pretty(inv, &result);
    Ok(if result["ok"] == Value::Bool(false) {
        2
    } else {
        0
    })
}

pub fn save(inv: &mut Invocation<'_>) -> Result<i32, CliError> {
    let name = inv.args.pos(0).unwrap_or_default().to_owned();
    let draft = draft(inv)?;
    let params = json!({
        "name": name,
        "draft": draft,
        "reason": inv.args.flag("reason").unwrap_or_default(),
        "overwrite": inv.args.has("overwrite"),
    });
    let result = inv.call("strategy.save", params).map_err(flag_words)?;
    pretty(inv, &result);
    Ok(0)
}

pub fn remove(inv: &mut Invocation<'_>) -> Result<i32, CliError> {
    let name = inv.args.pos(0).unwrap_or_default().to_owned();
    inv.call("strategy.remove", json!({"name": name}))
        .map_err(flag_words)?;
    pretty(inv, &json!({"name": name, "deleted": true}));
    Ok(0)
}

/// `pacer strategy` alone or with a word that is not a subcommand: the usage, exit 2.
pub fn usage(inv: &mut Invocation<'_>) -> Result<i32, CliError> {
    inv.io.error_line(&crate::help::usage_line(inv.verb));
    Ok(2)
}

fn format(view: &Value) -> String {
    let mut lines = vec![format!(
        "{} ({}) \u{b7} revision {}",
        text(&view["repo"]["label"]),
        text(&view["repo"]["key"]),
        text(&view["rev"])
    )];
    match view["executors"].as_array() {
        Some(executors) => lines.extend(
            executors
                .iter()
                .enumerate()
                .map(|(i, id)| format!("{}. {}", i + 1, text(id))),
        ),
        None => lines.push("Using global strategy".into()),
    }
    lines.join("\n")
}

fn text(value: &Value) -> String {
    match value {
        Value::String(s) => crate::output::strip_controls(s),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

pub fn project_list(inv: &mut Invocation<'_>) -> Result<i32, CliError> {
    let result = inv.call("project.strategy.list", json!({}))?;
    if inv.args.has("json") {
        pretty(inv, &result);
        return Ok(0);
    }
    let views = result.as_array().cloned().unwrap_or_default();
    if views.is_empty() {
        inv.io
            .line("No project overrides; repositories use the global strategy.");
    } else {
        let body = views.iter().map(format).collect::<Vec<_>>().join("\n\n");
        inv.io.line(&body);
    }
    Ok(0)
}

fn print_view(inv: &mut Invocation<'_>, view: &Value) {
    if inv.args.has("json") {
        pretty(inv, view);
    } else {
        inv.io.line(&format(view));
    }
}

fn current(inv: &mut Invocation<'_>) -> Result<(String, Value), CliError> {
    let repo = inv.args.flag("repo").unwrap_or_default().to_owned();
    let view = inv.call("project.strategy.get", json!({"repo": repo}))?;
    Ok((repo, view))
}

pub fn project_show(inv: &mut Invocation<'_>) -> Result<i32, CliError> {
    let (_, view) = current(inv)?;
    print_view(inv, &view);
    Ok(0)
}

pub fn project_set(inv: &mut Invocation<'_>) -> Result<i32, CliError> {
    let listed = inv.args.flag("executors").unwrap_or_default().to_owned();
    let executors: Vec<String> = listed
        .split(',')
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(str::to_owned)
        .collect();
    if executors.is_empty() {
        // An empty list is not a way to restore the global strategy; say what is.
        let repo = inv.args.flag("repo").unwrap_or("<path-or-key>");
        let repo = serde_json::to_string(repo).unwrap_or_default();
        return Err(CliError::invalid(format!(
            "--executors needs at least one executor id. To use the global strategy for this repository, run: pacer project strategy remove --repo {repo}"
        )));
    }
    let (repo, view) = current(inv)?;
    let result = inv.call(
        "project.strategy.set",
        json!({"repo": repo, "expect_rev": view["rev"], "executors": executors}),
    )?;
    print_view(inv, &result);
    Ok(0)
}

pub fn project_remove(inv: &mut Invocation<'_>) -> Result<i32, CliError> {
    let (repo, view) = current(inv)?;
    let result = inv.call(
        "project.strategy.remove",
        json!({"repo": repo, "expect_rev": view["rev"]}),
    )?;
    print_view(inv, &result);
    Ok(0)
}
