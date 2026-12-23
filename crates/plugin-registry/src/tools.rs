//! Plugin tools and commands for people, planners and executors (`plugin.tool.list`,
//! `plugin.tool.call`, `plugin.tool.allow`, `plugin.command.run`).
//!
//! The service decides who calls ([`crate::caller`]); the plugin is told, never asked. A
//! planner reaches only the plugins the person opted in (`plugin-tools.json`, its own file
//! because planner sessions can save strategies). An executor's call carries a seal with the
//! one folder it works in, for a plugin that declares `fs.tree`. Calls wait for each other
//! here ([`pool`]) so a few that hang cannot fill the pool.

use crate::{
    CallError,
    caller::{PluginCaller, resolve},
    host::Host,
    seal::{CallSeal, Caller, CanvasScope},
    tree::{TreeGrant, TreeMode},
};
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError},
};
use pacer_plugin_ops::tool_consent;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::time::Instant;

mod pool;
mod text;
use pool::{PER_PLUGIN, Place, Pool, SHARED};

/// The wall-clock deadline of one tool or command call.
pub const TOOL_DEADLINE: Duration = Duration::from_secs(60);
const ERROR_TEXT_MAX: usize = 2000;
const INPUT_MAX_BYTES: usize = 256 * 1024;
const FIELD_MAX_BYTES: usize = 128 * 1024;
const RESULT_MAX_BYTES: usize = 512 * 1024;
const BLOCKS_MAX: usize = 32;

/// What a tool or command call says about the canvas project it is for: the input's own values.
pub struct CanvasCall<'a> {
    pub caller: &'a PluginCaller,
    pub project: Option<&'a Value>,
    pub from: Option<&'a Value>,
    /// The boards it names, when it names any.
    pub boards: Option<Vec<String>>,
}

/// The canvas folders of one call. Dropping `hold` removes the private copies behind them.
#[derive(Default)]
pub struct CanvasGrant {
    pub trees: Vec<TreeGrant>,
    pub scope: Option<CanvasScope>,
    /// Folders left out of the call, for the plugin's log.
    pub notes: Vec<String>,
    pub hold: Option<Box<dyn std::any::Any + Send + Sync>>,
}

/// The registered canvas projects, as the service grants them to a plugin that declares
/// `canvas.projects`. The canvas crates are above this one, so the service sets it on the host.
pub trait CanvasGrants: Send + Sync {
    fn grant(&self, ctx: &Ctx, call: &CanvasCall<'_>) -> Result<CanvasGrant, CoreError>;
}

impl Host {
    /// Set once, by the service that hosts the plugins.
    pub fn set_canvas_grants(&self, grants: Arc<dyn CanvasGrants>) {
        let _ = self.canvas.set(grants);
    }
}

/// What a call is issued, and what must live until it ends.
struct Issued {
    seal: CallSeal,
    _hold: Option<Box<dyn std::any::Any + Send + Sync>>,
}

pub struct Tools {
    host: Arc<Host>,
    shared: Arc<Pool>,
    own: Mutex<HashMap<String, Arc<Pool>>>,
}

fn bad(message: impl Into<String>) -> CoreError {
    CoreError::new(Code::InvalidInput, message)
}

fn plugin_name(value: &str) -> bool {
    value.len() >= 2
        && value.len() <= 64
        && value.as_bytes()[0].is_ascii_alphanumeric()
        && value
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// The one field of `p`, which must be a plugin-grammar name.
fn name_param<'a>(p: &'a Value, key: &str) -> Result<&'a str, CoreError> {
    match p.get(key).and_then(Value::as_str) {
        Some(v) if plugin_name(v) => Ok(v),
        Some(_) => Err(bad(format!(
            "{key}: name is 2-64 lowercase letters, digits and hyphens"
        ))),
        None => Err(bad(format!("{key}: Invalid input: expected string"))),
    }
}

fn strict(p: &Value, allowed: &[&str]) -> Result<(), CoreError> {
    let Some(o) = p.as_object() else {
        return Err(bad("params: Invalid input: expected object"));
    };
    match o.keys().find(|k| !allowed.contains(&k.as_str())) {
        Some(k) => Err(bad(format!("params: Unrecognized key: \"{k}\""))),
        None => Ok(()),
    }
}

fn json_bytes(v: &Value) -> usize {
    v.to_string().len()
}

fn error_text(message: &str) -> String {
    message.chars().take(ERROR_TEXT_MAX).collect()
}

impl Tools {
    pub fn new(host: Arc<Host>) -> Self {
        Self {
            host,
            shared: Pool::new(SHARED, 1, "plugin tool call"),
            own: Mutex::default(),
        }
    }

    fn require_service(&self) -> Result<(), CoreError> {
        if self.host.is_serving() {
            Ok(())
        } else {
            Err(CoreError::new(
                Code::NotAllowed,
                "This operation requires a running service",
            )
            .hint("Start pacer serve, or open the pacer app."))
        }
    }

    /// The enabled plugins' manifests (idle, starting or ready), in id order.
    fn enabled(&self, ctx: &Ctx) -> Result<Vec<(String, Value)>, CoreError> {
        let mut out: Vec<(String, Value)> = self
            .host
            .snapshot(ctx)?
            .into_iter()
            .filter(|e| matches!(e.state.as_str(), "idle" | "starting" | "ready"))
            .filter_map(|e| e.manifest.map(|m| (e.id, m)))
            .collect();
        out.sort_by(|a, b| pacer_js_json::js_semantics::locale_compare(&a.0, &b.0));
        Ok(out)
    }

    /// `plugin.tool.list`: the tools this caller may call, with their MCP names.
    pub fn list(&self, ctx: &Ctx, p: &Value) -> Result<Value, CoreError> {
        strict(p, &[])?;
        self.require_service()?;
        let caller = resolve(ctx)?;
        let opted = tool_consent::planner_plugins(ctx);
        let mut tools = Vec::new();
        for (id, manifest) in self.enabled(ctx)? {
            if caller == PluginCaller::Planner && !opted.contains(&id) {
                continue;
            }
            for tool in manifest["contributes"]["mcpTools"]
                .as_array()
                .into_iter()
                .flatten()
            {
                let name = tool["name"].as_str().unwrap_or("");
                tools.push(json!({
                    "name": format!("plugin__{id}__{name}"), "plugin": id, "tool": name,
                    "description": format!("[plugin {id}] {}", text::agent_line(tool["description"].as_str().unwrap_or(""))),
                    "inputSchema": text::clean_schema(tool["inputSchema"].clone()),
                }));
            }
        }
        let mut result = json!({"caller":caller.kind(),"tools":tools});
        if !matches!(caller, PluginCaller::Executor { .. }) {
            let mut plugins: Vec<_> = self
                .host
                .snapshot(ctx)?
                .into_iter()
                .filter_map(|entry| {
                    if entry.never_enabled() {
                        return None;
                    }
                    let manifest = entry.manifest?;
                    let has = |point: &str| {
                        manifest["contributes"][point]
                            .as_array()
                            .is_some_and(|a| !a.is_empty())
                    };
                    (has("mcpTools") || has("commands"))
                        .then(|| json!({"id":entry.id,"allowed":opted.contains(&entry.id)}))
                })
                .collect();
            plugins.sort_by(|a, b| a["id"].as_str().cmp(&b["id"].as_str()));
            result["plugins"] = json!(plugins);
        }
        Ok(result)
    }

    /// `plugin.tool.allow`: only the person, and only for a plugin that has tools or commands.
    pub fn allow(&self, ctx: &Ctx, p: &Value) -> Result<Value, CoreError> {
        strict(p, &["plugin", "allow"])?;
        let id = name_param(p, "plugin")?;
        let allow = p["allow"]
            .as_bool()
            .ok_or_else(|| bad("allow: Invalid input: expected boolean"))?;
        let bearer = ctx
            .env
            .get(crate::caller::BEARER_ENV)
            .is_some_and(|v| !v.is_empty());
        if bearer || !pacer_messaging_ops::msg_ops::is_human_caller(ctx) {
            return Err(CoreError::new(
                Code::NotAllowed,
                format!(
                    "Only the person may change which plugin tools and commands planner sessions use, in their own terminal: pacer plugin tools {id} {}",
                    if allow { "on" } else { "off" }
                ),
            ));
        }
        if allow {
            let entries = self.host.snapshot(ctx)?;
            let entry = entries.iter().find(|e| e.id == id).ok_or_else(|| {
                CoreError::new(Code::UnknownPlugin, format!("unknown plugin {id}"))
            })?;
            let manifest = entry.manifest.as_ref().unwrap_or(&Value::Null);
            let has = |point: &str| manifest["contributes"].get(point).is_some();
            if !has("mcpTools") && !has("commands") {
                return Err(bad(format!("plugin {id} has no tools or commands")));
            }
            if (!entry.bundled && entry.grant.is_null()) || entry.never_enabled() {
                let hint = if entry.off_by_default {
                    "Run pacer canvas kinds, then pacer canvas enable <kind> in your own terminal."
                        .to_owned()
                } else {
                    format!("Enable it first: pacer plugin enable {id}")
                };
                return Err(CoreError::new(
                    Code::PluginUnavailable,
                    format!("plugin {id} is not enabled"),
                )
                .hint(hint));
            }
        }
        tool_consent::set_planner(ctx, id, allow)?;
        // As in TS, open apps and listeners learn that the plugins' configuration changed.
        match pacer_store::publish_config_change(ctx, "plugins") {
            Ok(report) => {
                for error in report.errors {
                    eprintln!("pacer: config publication failed: {error}");
                }
            }
            Err(error) => eprintln!("pacer: config publication failed: {error}"),
        }
        Ok(json!({"plugin": id, "allowed": allow}))
    }

    /// The manifest of an enabled plugin, or why it cannot be called.
    fn enabled_manifest(&self, ctx: &Ctx, id: &str) -> Result<Value, CoreError> {
        if let Some((_, m)) = self.enabled(ctx)?.into_iter().find(|(i, _)| i == id) {
            return Ok(m);
        }
        let entries = self.host.snapshot(ctx)?;
        match entries.iter().find(|e| e.id == id) {
            None => Err(CoreError::new(
                Code::UnknownPlugin,
                format!("unknown plugin {id}"),
            )),
            Some(e) => Err(CoreError::new(
                Code::PluginUnavailable,
                format!("plugin {id} is {}", e.state),
            )),
        }
    }

    fn opted_in(ctx: &Ctx, id: &str, caller: &PluginCaller) -> Result<(), CoreError> {
        if *caller != PluginCaller::Planner || tool_consent::planner_plugins(ctx).contains(id) {
            return Ok(());
        }
        Err(CoreError::new(
            Code::NotAllowed,
            format!("planner sessions may not call plugin {id}'s tools or commands"),
        )
        .hint(format!(
            "The person allows it in a terminal: pacer plugin tools {id} on"
        )))
    }

    fn unknown(what: &str, id: &str, name: &str, known: &[String]) -> CoreError {
        let hint = if known.is_empty() {
            format!("It has no {what}s.")
        } else {
            format!("It has: {}.", known.join(", "))
        };
        CoreError::new(Code::NotFound, format!("plugin {id} has no {what} {name}")).hint(hint)
    }

    /// What one call is issued. A plugin that declares `canvas.projects` gets the registered canvas
    /// projects ([`CanvasGrants`]) instead of the caller's own folder; its executor reaches only those
    /// inside its own worktree.
    async fn issue(
        &self,
        ctx: &Ctx,
        id: &str,
        manifest: &Value,
        call: CanvasCall<'_>,
    ) -> Result<Issued, CoreError> {
        let declares = |name: &str| {
            let capabilities = manifest["capabilities"].as_array().into_iter().flatten();
            capabilities.into_iter().any(|c| c["name"] == name)
        };
        if !(declares("fs.tree") && declares("canvas.projects")) {
            let seal = self.seal(ctx, manifest, call.caller)?;
            return Ok(Issued { seal, _hold: None });
        }
        let who = match call.caller {
            PluginCaller::Executor { remote: true, .. } => return Err(on_another_machine()),
            PluginCaller::Executor { .. } => Caller::Task,
            _ => Caller::Operator,
        };
        let grants = self.host.canvas.get().ok_or_else(|| {
            CoreError::new(
                Code::CapabilityDenied,
                "canvas projects are not available in this process",
            )
        })?;
        // It reads the canvas store and copies reports: off the request thread.
        let work = {
            let (grants, ctx) = (Arc::clone(grants), ctx.clone());
            let caller = call.caller.clone();
            let (project, from) = (call.project.cloned(), call.from.cloned());
            let boards = call.boards;
            move || {
                let call = CanvasCall {
                    caller: &caller,
                    project: project.as_ref(),
                    from: from.as_ref(),
                    boards,
                };
                grants.grant(&ctx, &call)
            }
        };
        let grant = tokio::task::spawn_blocking(work)
            .await
            .map_err(|e| CoreError::new(Code::Internal, e.to_string()))??;
        for note in &grant.notes {
            self.host.log_tagged(id, "canvas", note);
        }
        let mut seal = CallSeal::none(who);
        seal.trees = grant.trees;
        seal.canvas = grant.scope;
        Ok(Issued {
            seal,
            _hold: grant.hold,
        })
    }

    /// The trees this caller brings: none for a user or planner, the task's own folder for an
    /// executor, for a plugin that declares `fs.tree`. A task on another machine is refused
    /// for every plugin.
    fn seal(
        &self,
        ctx: &Ctx,
        manifest: &Value,
        caller: &PluginCaller,
    ) -> Result<CallSeal, CoreError> {
        let PluginCaller::Executor {
            workdir, remote, ..
        } = caller
        else {
            return Ok(CallSeal::none(Caller::Operator));
        };
        if *remote {
            return Err(on_another_machine());
        }
        let mut seal = CallSeal::none(Caller::Task);
        let declares = manifest["capabilities"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|c| c["name"] == "fs.tree");
        if declares {
            let denied = |m: &str| CoreError::new(Code::CapabilityDenied, m.to_owned());
            let pacer = std::fs::canonicalize(&ctx.pacer_home)
                .map_err(|_| denied("pacer home is not available"))?;
            let folder = PathBuf::from(workdir);
            let granted = match folder
                .strip_prefix(ctx.pacer_home.join("worktrees"))
                .or_else(|_| folder.strip_prefix(pacer.join("worktrees")))
            {
                // `<repository>/<task>` and maybe a folder of the worktree, which the executor
                // could have replaced with a link: grant the task folder, resolved from the home.
                Ok(inside) => {
                    let parts: Vec<_> = inside.components().take(2).collect();
                    if parts.len() < 2 {
                        return Err(denied("the task folder is not a worktree of this pacer"));
                    }
                    parts.iter().fold(pacer.join("worktrees"), |p, c| p.join(c))
                }
                // Outside the pacer worktrees the folder is granted exactly as recorded: a link
                // there is refused when the tree opens (as in TS), never followed here.
                Err(_) => folder,
            };
            // As in TS, the folder must be a directory that no link leads to; the tree broker
            // checks it again when it opens, so a swap after this point is refused too.
            let real = std::fs::symlink_metadata(&granted).is_ok_and(|m| m.is_dir())
                && std::fs::canonicalize(&granted).is_ok_and(|c| c == granted);
            if !real {
                return Err(denied(
                    "the task folder is missing, a link, or reached through one",
                ));
            }
            seal.trees.push(TreeGrant {
                name: "worktree".into(),
                path: granted,
                mode: TreeMode::ReadWrite,
            });
        }
        Ok(seal)
    }

    /// The plugin's own place first, then a shared one.
    async fn admit(&self, id: &str, until: Instant) -> Result<(Place, Place), CoreError> {
        let own = self
            .own
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(id.to_owned())
            .or_insert_with(|| Pool::new(PER_PLUGIN, 0, format!("plugin {id} tool call")))
            .clone();
        let own = own.enter(id, until).await?;
        Ok((own, self.shared.enter(id, until).await?))
    }

    /// One call within the deadline, its wait included. `valid` checks the result.
    async fn run(
        &self,
        ctx: &Ctx,
        (id, method): (&str, &str),
        params: Value,
        issued: Issued,
        valid: fn(&Value) -> bool,
    ) -> Result<Value, Failure> {
        let until = Instant::now() + TOOL_DEADLINE;
        let _places = self.admit(id, until).await.map_err(Failure::Pacer)?;
        let left = until.saturating_duration_since(Instant::now());
        let result = self
            .host
            .call_sealed(ctx, id, method, params, left, issued.seal)
            .await
            .map_err(|error| {
                own_reply(id, &error).map_or_else(|| Failure::Pacer(error.into()), Failure::Plugin)
            })?;
        if valid(&result) {
            return Ok(result);
        }
        let line = format!("invalid {method} result");
        self.host.log_tagged(id, "stderr", &line);
        Err(Failure::Pacer(CoreError::new(
            Code::PluginRefused,
            format!("plugin {id} returned an invalid {method} result"),
        )))
    }

    /// `plugin.tool.call`. Once the plugin is asked, whatever goes wrong (a timeout, an error
    /// reply, an oversized or malformed result) is a result with `isError`.
    pub async fn call(&self, ctx: &Ctx, p: &Value) -> Result<Value, CoreError> {
        strict(p, &["plugin", "tool", "input"])?;
        self.require_service()?;
        let caller = resolve(ctx)?;
        let id = name_param(p, "plugin")?;
        let tool = name_param(p, "tool")?;
        let input = p
            .get("input")
            .filter(|v| v.is_object())
            .ok_or_else(|| bad("input: Invalid input: expected object"))?;
        let manifest = self.enabled_manifest(ctx, id)?;
        // Before the tool is looked up, so a planner without the opt-in learns no tool names.
        Self::opted_in(ctx, id, &caller)?;
        let names = names_of(&manifest, "mcpTools");
        if !names.iter().any(|n| n == tool) {
            return Err(Self::unknown("tool", id, tool, &names));
        }
        if json_bytes(input) > INPUT_MAX_BYTES {
            return Err(bad(format!(
                "input: at most {INPUT_MAX_BYTES} bytes serialized"
            )));
        }
        let texts = |v: &Value| -> Vec<String> {
            let items = v.as_array().into_iter().flatten();
            items
                .filter_map(|b| b.as_str().map(str::to_owned))
                .collect()
        };
        let boards = match (&input["boards"], &input["board"]) {
            (boards @ Value::Array(_), _) => Some(texts(boards)),
            (_, Value::String(board)) => Some(vec![board.clone()]),
            _ => None,
        };
        let call = CanvasCall {
            caller: &caller,
            project: input.get("project"),
            from: input.get("from"),
            boards,
        };
        let issued = self.issue(ctx, id, &manifest, call).await?;
        let params = json!({"name": tool, "input": input, "caller": caller.wire()});
        let outcome = self
            .run(ctx, (id, "mcpTool.call"), params, issued, valid_tool_result)
            .await
            .map_err(Failure::into_inner);
        let result = match outcome {
            Ok(result) => result,
            Err(e) => {
                let code = serde_json::to_value(e.code)
                    .ok()
                    .and_then(|c| c.as_str().map(str::to_owned))
                    .unwrap_or_else(|| "internal".into());
                json!({"content": [{"type": "text", "text": format!("plugin {id} failed ({code}): {}", error_text(&e.message))}], "isError": true})
            }
        };
        let mut out = json!({"plugin": id});
        if let (Some(o), Some(r)) = (out.as_object_mut(), result.as_object()) {
            o.extend(r.clone());
        }
        Ok(out)
    }

    /// `plugin.command.run`. A failure to run it is an error; the command's own failure is
    /// its exit code.
    pub async fn command(&self, ctx: &Ctx, p: &Value) -> Result<Value, CoreError> {
        strict(p, &["plugin", "command", "argv", "stdin"])?;
        self.require_service()?;
        let caller = resolve(ctx)?;
        let id = name_param(p, "plugin")?;
        let command = name_param(p, "command")?;
        let argv = p["argv"]
            .as_array()
            .ok_or_else(|| bad("argv: Invalid input: expected array"))?;
        if argv.len() > 64
            || argv.iter().any(|a| {
                a.as_str()
                    .is_none_or(|s| s.chars().count() > 4096 || s.contains('\0'))
            })
        {
            return Err(bad(
                "argv: at most 64 strings of at most 4096 characters, with no NUL",
            ));
        }
        if json_bytes(&p["argv"]) > 256 * 1024 {
            return Err(bad("argv: at most 262144 bytes serialized"));
        }
        let stdin = match p.get("stdin") {
            None => None,
            Some(Value::String(s))
                if s.chars().count() <= 262_144 && json_bytes(&p["stdin"]) <= INPUT_MAX_BYTES =>
            {
                Some(s.clone())
            }
            Some(_) => return Err(bad("stdin: at most 256 KiB serialized")),
        };
        let manifest = self.enabled_manifest(ctx, id)?;
        Self::opted_in(ctx, id, &caller)?;
        let names = names_of(&manifest, "commands");
        if !names.iter().any(|n| n == command) {
            return Err(Self::unknown("command", id, command, &names));
        }
        let flag = |name: &str| flag_of(argv, name).map(|v| json!(v));
        let (project, from) = (flag("project"), flag("from"));
        let call = CanvasCall {
            caller: &caller,
            project: project.as_ref(),
            from: from.as_ref(),
            boards: flag_of(argv, "boards")
                .or_else(|| flag_of(argv, "board"))
                .map(|list| {
                    let parts = list.split(',').map(str::trim).filter(|b| !b.is_empty());
                    parts.map(str::to_owned).collect()
                }),
        };
        let issued = self.issue(ctx, id, &manifest, call).await?;
        let mut params = json!({"name": command, "argv": argv, "caller": caller.wire()});
        if let Some(stdin) = stdin {
            params["stdin"] = json!(stdin);
        }
        // The plugin's own error says whose it is; pacer's already says what failed.
        self.run(
            ctx,
            (id, "command.run"),
            params,
            issued,
            valid_command_result,
        )
        .await
        .map_err(|failure| match failure {
            Failure::Plugin(error) => CoreError {
                message: format!("plugin {id}: {}", error.message),
                ..error
            },
            Failure::Pacer(error) => error,
        })
    }
}

fn on_another_machine() -> CoreError {
    CoreError::new(
        Code::CapabilityDenied,
        "the task runs on another machine, so its directory cannot be granted",
    )
}

/// The value of a `--name value` or `--name=value` flag of a command's argv (`flagOfArgv`).
fn flag_of<'a>(argv: &'a [Value], name: &str) -> Option<&'a str> {
    let texts = || argv.iter().map(|a| a.as_str().unwrap_or_default());
    let joined = format!("--{name}=");
    if let Some(value) = texts().find_map(|a| a.strip_prefix(&joined)) {
        return Some(value);
    }
    let at = texts().position(|a| a.strip_prefix("--") == Some(name))?;
    argv.get(at + 1)?.as_str()
}

/// Why a call has no result: pacer refused or gave up on it, or the plugin's own error reply.
enum Failure {
    Pacer(CoreError),
    Plugin(CoreError),
}

impl Failure {
    fn into_inner(self) -> CoreError {
        match self {
            Self::Pacer(error) | Self::Plugin(error) => error,
        }
    }
}

/// `pluginReplyError`: the plugin's `{message, data: {code, hint}}`, which the host reports inside its own
/// text. A code pacer does not know is `plugin_unavailable`.
fn own_reply(id: &str, error: &CallError) -> Option<CoreError> {
    let CallError::Unavailable(text) = error else {
        return None;
    };
    let reply = text
        .strip_prefix(&format!("plugin {id}: plugin process is unavailable: "))
        .and_then(|json| serde_json::from_str::<Value>(json).ok())
        .filter(Value::is_object)?;
    let code = match reply["data"]["code"].as_str().unwrap_or_default() {
        "unknown_op" => Code::UnknownOp,
        "unknown_task" => Code::UnknownTask,
        "invalid_input" => Code::InvalidInput,
        "unknown_executor" => Code::UnknownExecutor,
        "conflict" => Code::Conflict,
        "not_allowed" => Code::NotAllowed,
        "plugin_timeout" => Code::PluginTimeout,
        "plugin_refused" => Code::PluginRefused,
        "capability_denied" => Code::CapabilityDenied,
        "unknown_plugin" => Code::UnknownPlugin,
        "not_found" => Code::NotFound,
        "too_large" => Code::TooLarge,
        _ => Code::PluginUnavailable,
    };
    let message = reply["message"].as_str().unwrap_or("plugin error");
    let error = CoreError::new(code, message);
    Some(match reply["data"]["hint"].as_str() {
        Some(hint) => error.hint(hint),
        None => error,
    })
}

fn names_of(manifest: &Value, point: &str) -> Vec<String> {
    manifest["contributes"][point]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|i| i["name"].as_str().map(str::to_owned))
        .collect()
}

fn only_keys(v: &Value, keys: &[&str]) -> bool {
    v.as_object().is_some_and(|o| {
        o.keys().all(|k| keys.contains(&k.as_str())) && keys.iter().all(|k| o.contains_key(*k))
    })
}

fn valid_tool_result(v: &Value) -> bool {
    only_keys(v, &["content", "isError"])
        && v["isError"].is_boolean()
        && v["content"].as_array().is_some_and(|blocks| {
            blocks.len() <= BLOCKS_MAX
                && blocks.iter().all(|b| {
                    only_keys(b, &["type", "text"])
                        && b["type"] == "text"
                        && b["text"].is_string()
                        && json_bytes(&b["text"]) <= FIELD_MAX_BYTES
                })
        })
        && json_bytes(v) <= RESULT_MAX_BYTES
}

fn valid_command_result(v: &Value) -> bool {
    only_keys(v, &["stdout", "stderr", "exitCode"])
        && ["stdout", "stderr"]
            .iter()
            .all(|k| v[*k].is_string() && json_bytes(&v[*k]) <= FIELD_MAX_BYTES)
        && v["exitCode"].as_u64().is_some_and(|n| n <= 255)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn a_plugins_own_error_keeps_its_code_and_text() {
        let error = |data: &str| {
            let text = format!("plugin fx: plugin process is unavailable: {data}");
            own_reply("fx", &CallError::Unavailable(text)).map(|e| (e.code, e.message, e.hint))
        };
        let own = r#"{"message":"no board","data":{"code":"not_found","hint":"List them."}}"#;
        let expected = (Code::NotFound, "no board".into(), Some("List them.".into()));
        assert_eq!(error(own), Some(expected));
        let odd = r#"{"message":"m","data":{"code":"made_up"}}"#;
        assert_eq!(
            error(odd),
            Some((Code::PluginUnavailable, "m".into(), None))
        );
        assert_eq!(error("stdout closed"), None);
    }

    #[test]
    fn results_are_checked_closed() {
        assert!(valid_tool_result(
            &json!({"content":[{"type":"text","text":"x"}],"isError":false})
        ));
        assert!(!valid_tool_result(
            &json!({"content":[{"type":"image","text":"x"}],"isError":false})
        ));
        assert!(!valid_tool_result(
            &json!({"content":[],"isError":false,"extra":1})
        ));
        assert!(valid_command_result(
            &json!({"stdout":"","stderr":"","exitCode":3})
        ));
        assert!(!valid_command_result(
            &json!({"stdout":"","stderr":"","exitCode":256})
        ));
        assert!(!valid_command_result(
            &json!({"stdout":1,"stderr":"","exitCode":0})
        ));
    }

    #[test]
    fn names_follow_the_plugin_grammar() {
        for ok in ["ab", "a-b-1"] {
            assert!(plugin_name(ok));
        }
        for bad in ["a", "A", "a_b", "-a", "../x", &"a".repeat(65)] {
            assert!(!plugin_name(bad), "{bad}");
        }
    }
}
