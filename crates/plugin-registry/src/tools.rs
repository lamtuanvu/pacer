//! Plugin tools and commands for people, planners and executors (`plugin.tool.list`,
//! `plugin.tool.call`, `plugin.tool.allow`, `plugin.command.run`).
//!
//! The service decides who calls ([`crate::caller`]); the plugin is told, never asked. A
//! planner reaches only the plugins the person opted in (`plugin-tools.json`, its own file
//! because planner sessions can save strategies). An executor's call carries a seal with the
//! one folder it works in, for a plugin that declares `fs.tree`. Calls wait for each other
//! here (four at a time, sixteen waiting) so a few that hang cannot fill the pool.

use crate::{
    caller::{PluginCaller, resolve},
    host::Host,
    seal::{CallSeal, Caller},
    tree::{TreeGrant, TreeMode},
};
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError},
};
use pacer_plugin_ops::tool_consent;
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

/// The wall-clock deadline of one tool or command call.
pub const TOOL_DEADLINE: Duration = Duration::from_secs(60);
const RUNNING: usize = 4;
const WAITING: usize = 16;
const ERROR_TEXT_MAX: usize = 2000;
const INPUT_MAX_BYTES: usize = 256 * 1024;
const FIELD_MAX_BYTES: usize = 128 * 1024;
const RESULT_MAX_BYTES: usize = 512 * 1024;
const BLOCKS_MAX: usize = 32;

pub struct Tools {
    host: Arc<Host>,
    admission: Admission,
}

/// Four calls run and sixteen wait; the rest are refused.
struct Admission {
    slots: Arc<tokio::sync::Semaphore>,
    waiting: Arc<AtomicUsize>,
}

/// Counts a caller as waiting until it is let in, or dropped while it queues.
struct Waiting(Arc<AtomicUsize>);

impl Drop for Waiting {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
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

impl Admission {
    fn new(running: usize) -> Self {
        Self {
            slots: Arc::new(tokio::sync::Semaphore::new(running)),
            waiting: Arc::new(AtomicUsize::new(0)),
        }
    }

    async fn admit(&self) -> Result<tokio::sync::OwnedSemaphorePermit, CoreError> {
        let full = || {
            CoreError::new(
                Code::PluginUnavailable,
                "plugin tool call capacity exhausted",
            )
        };
        if let Ok(permit) = self.slots.clone().try_acquire_owned() {
            return Ok(permit);
        }
        // The check and the increment are one step, so the bound is exact.
        self.waiting
            .try_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                (n < WAITING).then_some(n + 1)
            })
            .map_err(|_| full())?;
        // Dropped with the future, so a caller that gives up while queued gives its place back.
        let _waiting = Waiting(Arc::clone(&self.waiting));
        self.slots.clone().acquire_owned().await.map_err(|_| full())
    }
}

impl Tools {
    pub fn new(host: Arc<Host>) -> Self {
        Self {
            host,
            admission: Admission::new(RUNNING),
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
        out.sort_by(|a, b| a.0.cmp(&b.0));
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
                    "description": format!("[plugin {id}] {}", tool["description"].as_str().unwrap_or("")),
                    "inputSchema": tool["inputSchema"],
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
            if entry.grant.is_null() {
                return Err(CoreError::new(
                    Code::PluginUnavailable,
                    format!("plugin {id} is not enabled"),
                )
                .hint(format!("Enable it first: pacer plugin enable {id}")));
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
            return Err(CoreError::new(
                Code::CapabilityDenied,
                "the task runs on another machine, so its directory cannot be granted",
            ));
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

    async fn admit(&self) -> Result<tokio::sync::OwnedSemaphorePermit, CoreError> {
        self.admission.admit().await
    }

    async fn run(
        &self,
        ctx: &Ctx,
        id: &str,
        method: &str,
        params: Value,
        seal: CallSeal,
    ) -> Result<Value, CoreError> {
        let started = std::time::Instant::now();
        let _slot = self.admit().await?;
        let left = TOOL_DEADLINE.saturating_sub(started.elapsed());
        if left.is_zero() {
            return Err(CoreError::new(
                Code::PluginTimeout,
                "plugin call expired before admission",
            ));
        }
        Ok(self
            .host
            .call_sealed(ctx, id, method, params, left, seal)
            .await?)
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
        let seal = self.seal(ctx, &manifest, &caller)?;
        let params = json!({"name": tool, "input": input, "caller": caller.wire()});
        let outcome = self
            .run(ctx, id, "mcpTool.call", params, seal)
            .await
            .and_then(|v| {
                valid_tool_result(&v).then_some(v).ok_or_else(|| {
                    CoreError::new(
                        Code::Internal,
                        "plugin returned an invalid mcpTool.call result",
                    )
                })
            });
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
        let seal = self.seal(ctx, &manifest, &caller)?;
        let mut params = json!({"name": command, "argv": argv, "caller": caller.wire()});
        if let Some(stdin) = stdin {
            params["stdin"] = json!(stdin);
        }
        let result = self.run(ctx, id, "command.run", params, seal).await?;
        if !valid_command_result(&result) {
            return Err(CoreError::new(
                Code::InvalidInput,
                format!("plugin {id} returned an invalid command.run result"),
            ));
        }
        Ok(result)
    }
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

    #[tokio::test]
    async fn a_caller_that_drops_while_queued_gives_its_place_back() {
        let gate = Arc::new(Admission::new(1));
        let _held = gate.admit().await.unwrap();
        // Seventeen queue; sixteen fit, so the last is refused at once.
        let mut queued = Vec::new();
        for _ in 0..WAITING {
            let gate = Arc::clone(&gate);
            queued.push(tokio::spawn(async move { gate.admit().await.map(|_| ()) }));
        }
        tokio::task::yield_now().await;
        while gate.waiting.load(Ordering::Acquire) < WAITING {
            tokio::task::yield_now().await;
        }
        assert!(gate.admit().await.is_err(), "the 17th is refused");
        for task in &queued {
            task.abort();
        }
        for task in queued {
            let _ = task.await;
        }
        assert_eq!(gate.waiting.load(Ordering::Acquire), 0);
        // A later caller queues again (and is let in once the slot frees).
        let later = {
            let gate = Arc::clone(&gate);
            tokio::spawn(async move { gate.admit().await.map(|_| ()) })
        };
        while gate.waiting.load(Ordering::Acquire) < 1 {
            tokio::task::yield_now().await;
        }
        drop(_held);
        assert!(later.await.unwrap().is_ok());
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
