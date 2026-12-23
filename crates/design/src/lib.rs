//! The bundled `pacer-design` plugin (`plugins/pacer-design`), run inside the service: its MCP tools, the
//! commands of the same names (`pacer x pacer-design <name>`) and its workflow definitions.
//!
//! It is a plugin like any other to the host: every file it reads or writes goes through the capabilities
//! of its call ([`BuiltinCaps`]), judged as an installed plugin's requests are. Nothing here opens a file,
//! starts a program or uses the network, and a test keeps it so.
#![allow(clippy::result_large_err)] // CoreError is the shared public operation ABI.

mod access;
mod argv;
mod js;
mod source;
mod system;
mod tokens;
mod workflows;

use pacer_foundation::{
    Ctx,
    api::{Code, CoreError},
};
use pacer_plugin_ops::bundled::{Builtin, BuiltinCaps};
use serde_json::{Map, Value, json};
use std::{future::Future, pin::Pin};

/// The plugin's id.
pub const ID: &str = "pacer-design";
/// The body of its agent skill (`skill/design.md`).
pub const SKILL: &str = include_str!("../assets/skill/design.md");
const RUBRIC: &str = include_str!("../assets/rubric.md");
const NOT_YET: &str = "The design tools are not available in this build yet.";

/// The built-in, for `Host::set_builtins`.
pub struct Design;

type Input = Map<String, Value>;

/// The rubric text and the shape a critic answers in: `scores` maps each area to 1 to 5, `issues` lists
/// what to change.
fn critique_rubric() -> Value {
    let areas: Vec<&str> = RUBRIC
        .lines()
        .filter_map(|line| line.strip_prefix("## ").filter(|area| !area.is_empty()))
        .collect();
    json!({"rubric": RUBRIC, "areas": areas, "result": {"scores": {}, "issues": []}})
}

/// One tool, by its name: the text of its result, or of why it has none.
async fn run(name: &str, input: &Input, caps: &mut dyn BuiltinCaps) -> Result<String, String> {
    let result = match name {
        "critique-rubric" => critique_rubric(),
        "system-read" => system::read(input, caps).await?,
        "system-init" => system::init(input, caps).await?,
        _ => return Err(NOT_YET.to_owned()),
    };
    Ok(js::pretty(&result))
}

async fn answer(
    method: &str,
    params: &Value,
    caps: &mut dyn BuiltinCaps,
) -> Result<Value, CoreError> {
    let name = params["name"].as_str().unwrap_or_default();
    match method {
        "mcpTool.call" => {
            let empty = Map::new();
            let input = params["input"].as_object().unwrap_or(&empty);
            let (text, failed) = match run(name, input, caps).await {
                Ok(text) => (text, false),
                Err(text) => (text, true),
            };
            Ok(json!({"content": [{"type": "text", "text": text}], "isError": failed}))
        }
        "command.run" => {
            let argv = params["argv"].as_array().into_iter().flatten();
            let argv: Vec<&str> = argv.filter_map(Value::as_str).collect();
            let (stdout, stderr, code) = match argv::input(&argv) {
                Err(why) => (String::new(), format!("{why}\n"), 2),
                Ok(input) => match run(name, &input, caps).await {
                    Ok(text) => (format!("{text}\n"), String::new(), 0),
                    Err(text) => (String::new(), format!("{text}\n"), 1),
                },
            };
            Ok(json!({"stdout": stdout, "stderr": stderr, "exitCode": code}))
        }
        "workflow.definitions" => Ok(workflows::page(params["after"].as_str())),
        // A check that looked at nothing must never read as a clean board: the host says it failed.
        "canvas.check" => Err(CoreError::new(Code::PluginUnavailable, NOT_YET)),
        "diagnostic.ping" => Ok(pacer_plugin_ops::bundled::ping()),
        _ => Err(CoreError::new(
            Code::UnknownOp,
            format!("unknown plugin method {method}"),
        )),
    }
}

impl Builtin for Design {
    fn served(&self) -> &'static [&'static str] {
        &[
            "workflow",
            "mcpTools",
            "commands",
            "canvasCheck",
            "agentSkill",
        ]
    }

    fn call<'a>(
        &'a self,
        _ctx: &'a Ctx,
        method: &'a str,
        params: Value,
        caps: &'a mut dyn BuiltinCaps,
    ) -> Pin<Box<dyn Future<Output = Result<Value, CoreError>> + Send + 'a>> {
        Box::pin(async move { answer(method, &params, caps).await })
    }
}
