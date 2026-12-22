//! `workflow.validate`, `workflow.add` and `workflow.list`.
use crate::defs;
use crate::validate::check_source;
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError, NativeOp, OpFuture},
};
use serde_json::{Map, Value, json};

const OPS: [&str; 3] = ["workflow.validate", "workflow.add", "workflow.list"];
const SOURCE_MAX: usize = 262_144;

/// The credentials that make a caller something other than the person.
const CREDENTIALS: [&str; 4] = [
    "PACER_RUN_GRANT",
    "PACER_WORK_GRANT",
    "PACER_ENFORCEMENT_TOKEN",
    "PACER_ASSISTANT_GRANT",
];

fn set(ctx: &Ctx, name: &str) -> bool {
    ctx.env.get(name).is_some_and(|v| !v.is_empty())
}

/// Whether a request needs the TypeScript core: a caller that is not a plain person (a
/// grant, the orchestrator or executor role, an executor's working directory, or an ambient
/// task id for the reads a run participant may make). Their authorisation is the run
/// grant's, which the workflow engine pieces take over.
pub fn workflow_defs_stay_forwarded(ctx: &Ctx, op: &str) -> bool {
    if !OPS.contains(&op) {
        return false;
    }
    if CREDENTIALS.iter().any(|name| set(ctx, name)) {
        return true;
    }
    if matches!(
        ctx.env.get("PACER_ROLE").map(String::as_str),
        Some("orchestrator" | "executor")
    ) {
        return true;
    }
    if op != "workflow.add" && set(ctx, "PACER_TASK_ID") {
        return true;
    }
    let cwd = std::env::current_dir().unwrap_or_default();
    pacer_lifecycle::files_search::executor_session(ctx, &cwd, || {
        pacer_config::strategy::load_strategy(&ctx.pacer_home)
            .ok()
            .and_then(|s| {
                s.get("providers")?
                    .as_object()
                    .map(|m| m.keys().cloned().collect())
            })
            .unwrap_or_default()
    })
}

fn received(value: Option<&Value>) -> &'static str {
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

fn invalid(message: String) -> CoreError {
    CoreError::new(Code::InvalidInput, message)
}

/// `z.object({ source: z.string().min(1).max(262144) })` with `parseOpParams`' text.
fn source_param(params: &Value) -> Result<String, CoreError> {
    let object: &Map<String, Value> = match params {
        Value::Object(map) => map,
        Value::Null => {
            return Err(invalid(
                "source: Invalid input: expected string, received undefined".into(),
            ));
        }
        other => {
            return Err(invalid(format!(
                "params: Invalid input: expected object, received {}",
                received(Some(other))
            )));
        }
    };
    match object.get("source") {
        Some(Value::String(text)) => {
            let length = text.encode_utf16().count();
            if length < 1 {
                Err(invalid(
                    "source: Too small: expected string to have >=1 characters".into(),
                ))
            } else if length > SOURCE_MAX {
                Err(invalid(format!(
                    "source: Too big: expected string to have <={SOURCE_MAX} characters"
                )))
            } else {
                Ok(text.clone())
            }
        }
        other => Err(invalid(format!(
            "source: Invalid input: expected string, received {}",
            received(other)
        ))),
    }
}

/// `z.object({})`: extra keys are stripped, anything but an object is refused.
fn empty_param(params: &Value) -> Result<(), CoreError> {
    match params {
        Value::Object(_) | Value::Null => Ok(()),
        other => Err(invalid(format!(
            "params: Invalid input: expected object, received {}",
            received(Some(other))
        ))),
    }
}

fn error_list(errors: &[crate::shape::WorkflowError]) -> Value {
    Value::Array(
        errors
            .iter()
            .map(|e| json!({"path": e.path, "message": e.message}))
            .collect(),
    )
}

fn validate<'a>(_ctx: &'a Ctx, params: Value) -> OpFuture<'a> {
    Box::pin(async move {
        let source = source_param(&params)?;
        let checked = check_source(&source);
        Ok(json!({"ok": checked.errors.is_empty(), "errors": error_list(&checked.errors)}))
    })
}

fn add<'a>(ctx: &'a Ctx, params: Value) -> OpFuture<'a> {
    Box::pin(async move {
        let source = source_param(&params)?;
        let checked = check_source(&source);
        let Some(def) = checked.def.filter(|_| checked.errors.is_empty()) else {
            let shown = checked
                .errors
                .iter()
                .map(|e| format!("{}: {}", e.path, e.message))
                .collect::<Vec<_>>()
                .join("; ");
            let message = if shown.is_empty() {
                "invalid workflow".to_owned()
            } else {
                shown
            };
            let mut data = Map::new();
            data.insert("errors".into(), error_list(&checked.errors));
            return Err(CoreError::new(Code::InvalidInput, message)
                .hint("Fix the reported errors and add again.")
                .data(data));
        };
        let added = defs::with_store(ctx, |db| defs::add_definition(db, &def, &source, ctx.now))?;
        Ok(json!({"id": added.id, "version": added.version, "created": added.created}))
    })
}

fn list<'a>(ctx: &'a Ctx, params: Value) -> OpFuture<'a> {
    Box::pin(async move {
        empty_param(&params)?;
        let mut rows = defs::with_store(ctx, |db| defs::list_definitions(db))?;
        // The compiled-in `pacer-dev` workflows are disabled with their plugin, as the plugin's rows are in TypeScript.
        // `listDefinitions` reads no plugin configuration, so a strategy file that cannot be read leaves the
        // stored flag as it is and never fails the list.
        for row in &mut rows {
            if let Ok(Some(_)) = crate::plugins::bundled_workflow_plugin_off(
                ctx,
                row["origin"].as_str(),
                row["id"].as_str(),
            ) {
                row["disabled"] = Value::Bool(true);
            }
        }
        Ok(Value::Array(rows))
    })
}

/// The definition operations (S6.W1); the run operations are in `pacer-workflow-run`.
pub fn ops() -> &'static [NativeOp] {
    &DEFINITION_OPS
}

const DEFINITION_OPS: [NativeOp; 3] = [
    NativeOp {
        name: "workflow.validate",
        call: validate,
    },
    NativeOp {
        name: "workflow.add",
        call: add,
    },
    NativeOp {
        name: "workflow.list",
        call: list,
    },
];
