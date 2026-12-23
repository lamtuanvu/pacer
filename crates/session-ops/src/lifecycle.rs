//! Native session lifecycle admission (`src/api/ops-session.ts`, `src/api/ops-agent-sessions.ts`).
//!
//! Rust refuses enforcement identities and validates the params as Zod does. `task.*` answers here;
//! the conversation and agent session operations have handlers of their own. While the core runs it
//! keeps the starts and stops of added agent sessions: an admitted one reaches it over the private
//! bridge on HTTP and unchanged on stdio.
#![allow(clippy::result_large_err)]
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError, OpFuture},
};
use pacer_sessions::params::{
    MAX_ATTACHMENTS, MAX_EXECUTOR_LEN, MAX_SAFE_INTEGER, MAX_SESSION_REQUEST, valid_draft_uuid,
    valid_session_id,
};
use pacer_store::{TaskStore, is_task_id};
use serde_json::{Map, Value, json};

const ID_PATTERN: &str = "/^[A-Za-z0-9_-]{1,128}$/";

const OPS: &[&str] = &[
    "session.create",
    "session.resume",
    "session.end",
    "session.prepare",
    "session.draft.create",
    "session.file.read",
    "session.attachment.prepare",
    "session.agent.create",
    "session.agent.list",
    "session.agent.get",
    "session.agent.end",
    "session.agent.retry",
    "session.agent.resume",
    "task.attach",
    "task.session",
    "task.takeover",
    "task.hand_back",
];

/// Operations whose number fields are `z.number().int().positive()`.
const NUMBER_FIELDS: &[(&str, &str)] = &[
    ("session.resume", "expect_rev"),
    ("session.end", "expect_rev"),
    ("session.file.read", "attempt"),
    ("session.agent.end", "expect_rev"),
    ("session.agent.retry", "expect_rev"),
    ("session.agent.resume", "expect_rev"),
];

/// HTTP / stdio caller metadata for native session ops that need a human label.
#[derive(Clone, Default)]
pub struct AdmitExtras {
    pub hand_back_by: Option<String>,
}

/// How a front door answers a request Rust did not refuse.
#[derive(Debug, PartialEq)]
pub enum Admission {
    /// Rust owns the reply.
    Native(Value),
    /// Core runs the operation.
    Core,
}

/// Operations a front door answers through [`admit_with`]. The conversation operations, and with
/// the core off the added agent sessions, are plain registry operations.
pub fn uses_admission(op: &str) -> bool {
    let registry = op.starts_with("session.agent.") && pacer_foundation::core_off::is_off();
    OPS.contains(&op) && !super::conversation::owns(op) && !registry
}

pub(crate) fn authorize(ctx: &Ctx) -> Result<(), CoreError> {
    if ctx
        .env
        .get("PACER_ENFORCEMENT_TOKEN")
        .is_some_and(|token| !token.is_empty())
    {
        return Err(CoreError::new(
            Code::NotAllowed,
            "Enforcement identity only reports a native child denial",
        ));
    }
    Ok(())
}

/// The registry entry; the front doors call [`admit`] instead.
pub fn session_lifecycle_stub(_: &Ctx, _: Value) -> OpFuture<'_> {
    Box::pin(async {
        Err(CoreError::new(
            Code::Unavailable,
            "session lifecycle bridge unavailable",
        ))
    })
}

fn strict(op: &str) -> Option<&'static [&'static str]> {
    match op {
        "session.agent.list" => Some(&["task_id"]),
        "session.agent.get" => Some(&["task_id", "id"]),
        "session.agent.create" => Some(&["task_id", "request_id", "executor", "request"]),
        "session.agent.end" | "session.agent.retry" | "session.agent.resume" => {
            Some(&["task_id", "id", "expect_rev"])
        }
        _ => None,
    }
}

/// Inputs whose Zod reply depends on JavaScript details `serde_json` does not keep: number
/// literals outside the safe integers, `__proto__` keys, the order of several unknown keys and
/// oversized attachment lists, whose issues Zod interleaves. An assistant grant is answered by
/// Core's authorization. With the core off nothing is forwarded: a policy and an endpoint account
/// are handled where the session starts, an Orca account is refused there, and an odd body gets
/// this module's own validation text.
pub fn session_lifecycle_stays_forwarded(ctx: &Ctx, op: &str, params: &Value) -> bool {
    if pacer_foundation::core_off::is_off() {
        return false;
    }
    let executor_identity = ctx
        .env
        .get("PACER_ROLE")
        .is_some_and(|role| role == "executor" || role == "orchestrator")
        || [
            "PACER_WORK_GRANT",
            "PACER_RUN_GRANT",
            "PACER_ASSISTANT_GRANT",
            "PACER_ENFORCEMENT_TOKEN",
        ]
        .iter()
        .any(|key| ctx.env.get(*key).is_some_and(|value| !value.is_empty()));
    if !executor_identity
        && matches!(op, "session.create" | "session.resume")
        && let Ok(strategy) = pacer_config::strategy::load_strategy(&ctx.pacer_home)
    {
        let policy = strategy["plugins"]["policy"]["mode"] == "closed"
            || strategy["plugins"]["installed"]
                .as_object()
                .into_iter()
                .flat_map(|m| m.iter())
                .any(|(id, grant)| {
                    grant["policy"] == true
                        && !strategy["plugins"]["disabled"]
                            .as_array()
                            .is_some_and(|disabled| disabled.iter().any(|v| v == id))
                });
        let selected = if op == "session.create" {
            params["executor"].as_str().map(str::to_owned)
        } else {
            params["id"]
                .as_str()
                .and_then(|id| read_task(ctx, id))
                .flatten()
                .and_then(|t| t["requestedExecutor"].as_str().map(str::to_owned))
        };
        let adapted = selected
            .as_deref()
            .and_then(|id| pacer_lifecycle::resolve_runner(&strategy, id))
            .is_some_and(|runner| {
                let account = &strategy["accounts"][runner["account"].as_str().unwrap_or_default()];
                account.get("connection").is_some_and(|v| !v.is_null())
                    || account["source"] == "orca"
            });
        if policy || adapted {
            return true;
        }
    }
    if super::conversation::owns(op) {
        return false;
    }
    if !uses_admission(op) {
        return false;
    }
    if ctx
        .env
        .get("PACER_ASSISTANT_GRANT")
        .is_some_and(|grant| !grant.is_empty())
    {
        return true;
    }
    let Value::Object(map) = params else {
        return false;
    };
    if map.contains_key("__proto__") {
        return true;
    }
    if let Some(known) = strict(op) {
        let unknown: Vec<&String> = map
            .keys()
            .filter(|key| !known.contains(&key.as_str()))
            .collect();
        let plain = |key: &str| {
            key.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
                && key.parse::<f64>().is_err()
        };
        if unknown.len() > 1 || unknown.iter().any(|key| !plain(key)) {
            return true;
        }
    }
    let inexact = NUMBER_FIELDS
        .iter()
        .filter(|(name, _)| *name == op)
        .filter_map(|(_, field)| map.get(*field))
        .any(|value| matches!(value, Value::Number(_)) && safe_integer(value).is_none());
    inexact
        || (op == "session.create"
            && (map
                .get("attachments")
                .and_then(Value::as_array)
                .is_some_and(|list| list.len() > MAX_ATTACHMENTS)
                || map
                    .get("workspace")
                    .and_then(Value::as_object)
                    .is_some_and(|workspace| workspace.contains_key("__proto__"))))
}

fn safe_integer(value: &Value) -> Option<i64> {
    value
        .as_i64()
        .filter(|n| n.unsigned_abs() <= MAX_SAFE_INTEGER)
}

fn type_name(value: Option<&Value>) -> &'static str {
    match value {
        None => "undefined",
        Some(Value::Null) => "null",
        Some(Value::Bool(_)) => "boolean",
        Some(Value::Number(_)) => "number",
        Some(Value::String(_)) => "string",
        Some(Value::Array(_)) => "array",
        Some(Value::Object(_)) => "object",
    }
}

fn expected(path: &str, kind: &str, value: Option<&Value>) -> String {
    format!(
        "{path}: Invalid input: expected {kind}, received {}",
        type_name(value)
    )
}

/// One object's fields, collected in schema order as Zod reports them.
struct Fields<'a> {
    map: &'a Map<String, Value>,
    prefix: &'static str,
    issues: Vec<String>,
}

impl<'a> Fields<'a> {
    fn path(&self, name: &str) -> String {
        format!("{}{name}", self.prefix)
    }

    fn id(&mut self, name: &str) {
        self.pattern(name, self.map.get(name));
    }

    fn optional_id(&mut self, name: &str) {
        if self.map.contains_key(name) {
            self.id(name);
        }
    }

    fn pattern(&mut self, name: &str, value: Option<&Value>) {
        match value {
            Some(Value::String(id)) if valid_session_id(id) => {}
            Some(Value::String(_)) => self.issues.push(format!(
                "{}: Invalid string: must match pattern {ID_PATTERN}",
                self.path(name)
            )),
            other => self
                .issues
                .push(expected(&self.path(name), "string", other)),
        }
    }

    /// `z.string().min(1).max(max)`, which counts code points.
    fn text(&mut self, name: &str, max: Option<usize>) {
        match self.map.get(name) {
            Some(Value::String(text)) => {
                let length = text.chars().count();
                if length < 1 {
                    self.issues.push(format!(
                        "{}: Too small: expected string to have >=1 characters",
                        self.path(name)
                    ));
                } else if let Some(max) = max.filter(|max| length > *max) {
                    self.issues.push(format!(
                        "{}: Too big: expected string to have <={max} characters",
                        self.path(name)
                    ));
                }
            }
            other => self
                .issues
                .push(expected(&self.path(name), "string", other)),
        }
    }

    fn optional_string(&mut self, name: &str) {
        match self.map.get(name) {
            None | Some(Value::String(_)) => {}
            other => self
                .issues
                .push(expected(&self.path(name), "string", other)),
        }
    }

    fn uuid(&mut self, name: &str) {
        match self.map.get(name) {
            Some(Value::String(text)) if valid_draft_uuid(text) => {}
            Some(Value::String(_)) => self
                .issues
                .push(format!("{}: Invalid UUID", self.path(name))),
            other => self
                .issues
                .push(expected(&self.path(name), "string", other)),
        }
    }

    /// `z.number().int().positive()`; inexact literals were forwarded before this runs.
    fn positive(&mut self, name: &str) {
        match self.map.get(name) {
            Some(value @ Value::Number(_)) => {
                if safe_integer(value).is_none() {
                    self.issues
                        .push(format!("{}: Expected a safe integer", self.path(name)));
                    return;
                }
                if safe_integer(value).is_some_and(|n| n <= 0) {
                    self.issues.push(format!(
                        "{}: Too small: expected number to be >0",
                        self.path(name)
                    ));
                }
            }
            other => self
                .issues
                .push(expected(&self.path(name), "number", other)),
        }
    }

    fn workspace(&mut self) {
        let value = self.map.get("workspace");
        let Some(Value::Object(workspace)) = value else {
            self.issues.push(expected("workspace", "object", value));
            return;
        };
        let mut inner = Fields {
            map: workspace,
            prefix: "workspace.",
            issues: Vec::new(),
        };
        match workspace.get("mode").and_then(Value::as_str) {
            Some("new") => inner.text("base", None),
            Some("current") => inner.text("path", None),
            _ => inner.issues.push(
                "workspace.mode: Invalid discriminator value. Expected 'new' | 'current'".into(),
            ),
        }
        self.issues.append(&mut inner.issues);
    }

    fn attachments(&mut self) {
        let value = self.map.get("attachments");
        let Some(Value::Array(list)) = value else {
            self.issues.push(expected("attachments", "array", value));
            return;
        };
        if list.len() > MAX_ATTACHMENTS {
            self.issues
                .push("attachments: Choose at most 20 distinct attachments".into());
        }
        for (index, item) in list.iter().enumerate() {
            match item {
                Value::String(text) if valid_draft_uuid(text) => {}
                Value::String(_) => self
                    .issues
                    .push(format!("attachments.{index}: Invalid UUID")),
                other => self.issues.push(expected(
                    &format!("attachments.{index}"),
                    "string",
                    Some(other),
                )),
            }
        }
    }

    fn target(&mut self) {
        let valid = self
            .map
            .get("target")
            .and_then(Value::as_str)
            .is_some_and(|target| ["app", "orca", "here", "terminal", "tmux"].contains(&target));
        if !valid {
            self.issues.push(
                r#"target: Invalid option: expected one of "app"|"orca"|"here"|"terminal"|"tmux""#
                    .into(),
            );
        }
    }

    /// `.strict()` reports unknown keys after the fields.
    fn unknown_key(&mut self, known: &[&str]) {
        if let Some(key) = self.map.keys().find(|key| !known.contains(&key.as_str())) {
            self.issues
                .push(format!("params: Unrecognized key: \"{key}\""));
        }
    }
}

pub(crate) fn validate(op: &str, params: &Value) -> Result<(), CoreError> {
    let empty = Map::new();
    let map = match params {
        Value::Null => &empty,
        Value::Object(map) => map,
        other => {
            return Err(CoreError::new(
                Code::InvalidInput,
                expected("params", "object", Some(other)),
            ));
        }
    };
    let mut f = Fields {
        map,
        prefix: "",
        issues: Vec::new(),
    };
    match op {
        "session.create" => {
            f.id("request_id");
            f.uuid("draftId");
            f.text("request", Some(MAX_SESSION_REQUEST));
            f.text("repo", None);
            f.text("executor", Some(MAX_EXECUTOR_LEN));
            f.workspace();
            f.attachments();
        }
        "session.resume" | "session.end" => {
            f.id("id");
            f.positive("expect_rev");
        }
        "session.prepare" => {
            f.text("repo", None);
            f.optional_string("executor");
        }
        "session.file.read" => {
            f.id("id");
            f.positive("attempt");
            f.text("reference", Some(4096));
        }
        "session.attachment.prepare" => {
            f.id("id");
            f.uuid("attachmentId");
        }
        "session.agent.create" => {
            f.id("task_id");
            f.id("request_id");
            f.text("executor", Some(MAX_EXECUTOR_LEN));
            f.text("request", Some(MAX_SESSION_REQUEST));
        }
        "session.agent.list" => f.optional_id("task_id"),
        "session.agent.get" => {
            f.id("task_id");
            f.uuid("id");
        }
        "session.agent.end" | "session.agent.retry" | "session.agent.resume" => {
            f.id("task_id");
            f.uuid("id");
            f.positive("expect_rev");
        }
        "task.attach" => {
            f.id("id");
            f.target();
        }
        "task.session" | "task.takeover" | "task.hand_back" => f.id("id"),
        _ => {}
    }
    if let Some(known) = strict(op) {
        f.unknown_key(known);
    }
    if f.issues.is_empty() {
        Ok(())
    } else {
        Err(CoreError::new(Code::InvalidInput, f.issues.join("; ")))
    }
}

/// `readTask`. `None` leaves a store Rust cannot read to Core, which reports its own failure.
fn read_task(ctx: &Ctx, id: &str) -> Option<Option<Value>> {
    if !is_task_id(id) {
        return Some(None);
    }
    let mut store = TaskStore::open(&ctx.pacer_home).ok()?;
    store.read(id).ok()
}

/// Refuses or answers `op`; [`Admission::Core`] leaves the operation to Core.
pub fn admit(ctx: &Ctx, op: &str, params: &Value) -> Result<Admission, CoreError> {
    admit_with(ctx, op, params, &AdmitExtras::default())
}

/// [`admit_with`] for a front door, off its async workers. A takeover waits up to 30 s for the
/// attempt to stop. On a worker that wait can leave nobody polling the runtime's timers and
/// sockets, so the service stands still, with it the supervision that ends the attempt.
pub async fn admit_blocking(
    ctx: &Ctx,
    op: &str,
    params: &Value,
    extras: AdmitExtras,
) -> Result<Admission, CoreError> {
    let (ctx, op, params) = (ctx.clone(), op.to_owned(), params.clone());
    tokio::task::spawn_blocking(move || admit_with(&ctx, &op, &params, &extras))
        .await
        .unwrap_or_else(|e| Err(CoreError::new(Code::Internal, e.to_string())))
}

/// Like [`admit`], with caller metadata from the front door. It blocks: async callers use
/// [`admit_blocking`].
pub fn admit_with(
    ctx: &Ctx,
    op: &str,
    params: &Value,
    extras: &AdmitExtras,
) -> Result<Admission, CoreError> {
    authorize(ctx)?;
    validate(op, params)?;
    match op {
        "session.agent.list" => Ok(Admission::Native(super::agents_ops::list(ctx, params)?)),
        "session.agent.get" => Ok(Admission::Native(super::agents_ops::get(ctx, params)?)),
        "task.session" => {
            let id = params.get("id").and_then(Value::as_str).unwrap_or_default();
            if !is_task_id(id) {
                return Err(CoreError::new(
                    Code::UnknownTask,
                    format!("unknown task {id}"),
                ));
            }
            let mut store = TaskStore::open(&ctx.pacer_home)
                .map_err(|error| CoreError::new(Code::Internal, error.to_string()))?;
            if store
                .read(id)
                .map_err(|error| CoreError::new(Code::Internal, error.to_string()))?
                .is_none()
            {
                return Err(CoreError::new(
                    Code::UnknownTask,
                    format!("unknown task {id}"),
                ));
            }
            // `session_info` is async (orca probes). Run it off the caller's task thread so
            // admission stays synchronous without nesting runtimes on a current-thread handle.
            let ctx = ctx.clone();
            let id = id.to_owned();
            let reply = std::thread::scope(|scope| {
                scope
                    .spawn(|| {
                        tokio::runtime::Builder::new_current_thread()
                            .enable_all()
                            .build()
                            .map_err(|error| CoreError::new(Code::Unavailable, error.to_string()))
                            .and_then(|rt| rt.block_on(super::info::session_info(&ctx, &id, true)))
                    })
                    .join()
                    .map_err(|_| {
                        CoreError::new(Code::Unavailable, "session info worker panicked")
                    })?
            })?;
            Ok(Admission::Native(reply))
        }
        "task.takeover" => {
            let id = params.get("id").and_then(Value::as_str).unwrap_or_default();
            let ctx = ctx.clone();
            let id = id.to_owned();
            let reply = std::thread::scope(|scope| {
                scope
                    .spawn(|| {
                        tokio::runtime::Builder::new_current_thread()
                            .enable_all()
                            .build()
                            .map_err(|error| CoreError::new(Code::Unavailable, error.to_string()))
                            .and_then(|rt| {
                                rt.block_on(super::takeover::takeover_task(
                                    &ctx,
                                    &id,
                                    None,
                                    &super::opener::TerminalDeps::native(&ctx),
                                ))
                            })
                    })
                    .join()
                    .map_err(|_| {
                        CoreError::new(Code::Unavailable, "task takeover worker panicked")
                    })?
            })?;
            Ok(Admission::Native(reply))
        }
        "task.hand_back" => {
            let id = params.get("id").and_then(Value::as_str).unwrap_or_default();
            if !is_task_id(id) {
                return Err(CoreError::new(
                    Code::UnknownTask,
                    format!("unknown task {id}"),
                ));
            }
            let by = extras.hand_back_by.clone().unwrap_or_else(|| "api".into());
            Ok(Admission::Native(super::takeover::hand_back_task(
                ctx, id, &by,
            )?))
        }
        "task.attach" => {
            let id = params.get("id").and_then(Value::as_str).unwrap_or_default();
            let target = params
                .get("target")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let ctx = ctx.clone();
            let id = id.to_owned();
            let target = target.to_owned();
            let reply = std::thread::scope(|scope| {
                scope
                    .spawn(|| {
                        tokio::runtime::Builder::new_current_thread()
                            .enable_all()
                            .build()
                            .map_err(|error| CoreError::new(Code::Unavailable, error.to_string()))
                            .and_then(|rt| {
                                rt.block_on(super::open_session::open_session_native(
                                    &ctx, &id, &target,
                                ))
                            })
                    })
                    .join()
                    .map_err(|_| CoreError::new(Code::Unavailable, "task attach worker panicked"))?
            })?;
            Ok(Admission::Native(reply))
        }
        _ => Ok(Admission::Core),
    }
}

/// The private bridge request, with the caller's raw client headers for Core to validate.
pub fn bridge_request(
    op: &str,
    params: Value,
    client: Option<&str>,
    client_instance: Option<&str>,
) -> Value {
    json!({ "op": op, "params": params, "client": client, "clientInstance": client_instance })
}

#[cfg(test)]
#[path = "../tests/lifecycle/tests.rs"]
mod tests;
