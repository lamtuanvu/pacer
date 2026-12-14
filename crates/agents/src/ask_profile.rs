//! Ask-mode mappings on the S1 protocols. These are direct launches: no wrapper or disk journal.
//! Only the injected server's exact tools may be approved, after its health was checked.
use pacer_exec::driver::PermissionProfile;
use serde_json::{Value, json};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Adapter {
    Claude,
    Codex,
    Acp,
}

impl Adapter {
    pub fn binary(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::Acp => "opencode",
        }
    }
}

pub const GRANT_ENV: &str = "PACER_ASSISTANT_GRANT";
pub const MCP_ENV: [&str; 7] = [
    "HOME",
    "PATH",
    "PACER_LOGIN_ENV",
    GRANT_ENV,
    "PACER_ASSISTANT_URL",
    "PACER_ASSISTANT_TURN",
    "PACER_HOME",
];
pub const CLAUDE_DISALLOWED: &str = "Bash,PowerShell,REPL,Read,Write,Edit,MultiEdit,Glob,Grep,WebFetch,WebSearch,Agent,Task,Skill,ToolSearch,NotebookEdit,NotebookRead,BashOutput,LSP,Monitor,ListMcpResourcesTool,ReadMcpResourceTool";
pub const CODEX_FEATURES_OFF: &[&str] = &[
    "hooks",
    "shell_tool",
    "view_image",
    "image_generation",
    "apps",
    "browser_use",
    "browser_use_external",
    "in_app_browser",
    "computer_use",
    "code_mode",
    "code_mode_host",
    "enable_mcp_apps",
    "multi_agent",
    "memories",
    "plugins",
];

/// Claude config on argv contains variable references only. The turn grant is never an argument.
pub fn claude_mcp(command: &str) -> String {
    let env: serde_json::Map<String, Value> = MCP_ENV
        .iter()
        .map(|k| (k.to_string(), json!(format!("${{{k}}}"))))
        .collect();
    json!({"mcpServers":{"pacer":{"command":command,"args":["mcp","--assistant"],"env":env}}})
        .to_string()
}

pub fn argv(
    adapter: Adapter,
    model: Option<&str>,
    session: Option<&str>,
    system_file: &str,
    mcp_command: &str,
    tools: bool,
) -> Result<Vec<String>, String> {
    if model.is_some_and(|m| !crate::program::is_argv_token(m)) {
        return Err("The assistant model is not a plain argument.".into());
    }
    let strings = |a: &[&str]| a.iter().map(|a| a.to_string()).collect::<Vec<_>>();
    let mut args = match adapter {
        Adapter::Claude => {
            let mut a = strings(&[
                "claude",
                "-p",
                "--input-format=stream-json",
                "--output-format=stream-json",
                "--verbose",
                "--include-hook-events",
                "--include-partial-messages",
                "--tools=",
            ]);
            a.extend([
                format!("--disallowedTools={CLAUDE_DISALLOWED}"),
                format!(
                    "--mcp-config={}",
                    if tools {
                        claude_mcp(mcp_command)
                    } else {
                        "{\"mcpServers\":{}}".into()
                    }
                ),
                "--strict-mcp-config".into(),
                "--setting-sources=".into(),
                "--settings={\"disableAllHooks\":true}".into(),
                "--disable-slash-commands".into(),
                "--permission-mode=dontAsk".into(),
                "--permission-prompts=host".into(),
                "--permission-prompt-tool=stdio".into(),
                format!("--system-prompt-file={system_file}"),
            ]);
            if tools {
                a.push("--allowedTools=mcp__pacer__*".into());
            }
            if let Some(id) = session {
                if uuid::Uuid::parse_str(id).is_err() {
                    return Err("Invalid Claude session id.".into());
                }
                a.push(format!("--resume={id}"));
            } else {
                a.push(format!("--session-id={}", uuid::Uuid::new_v4()));
            }
            a
        }
        Adapter::Codex => strings(&["codex", "-s", "read-only", "-a", "never", "app-server"]),
        Adapter::Acp => strings(&["opencode", "acp"]),
    };
    if adapter == Adapter::Claude
        && let Some(m) = model
    {
        args.push(format!("--model={m}"));
    }
    Ok(args)
}

/// The stricter ask gate: uncertain S1 harnesses may run autonomous tasks, never ask turns.
pub fn supported(
    adapter: Adapter,
    version: Option<&str>,
    capabilities: &[String],
) -> Result<(), String> {
    match adapter {
        Adapter::Claude => match crate::claude::harness_check(version, capabilities) {
            crate::claude::HarnessCheck::Supported { .. } => Ok(()),
            crate::claude::HarnessCheck::Uncertain { reason, .. } => Err(reason),
        },
        Adapter::Codex => match crate::codex::harness_check(
            version,
            Some(capabilities.iter().any(|c| c == "experimentalApi")),
        ) {
            crate::codex::HarnessCheck::Supported { .. } => Ok(()),
            crate::codex::HarnessCheck::Uncertain { reason, .. } => Err(reason),
        },
        Adapter::Acp => {
            if version == Some("2.2.3") && capabilities.iter().any(|c| c == "acp:1") {
                Ok(())
            } else {
                Err(
                    "opencode needs tested version 2.2.3 and the acp:1 capability for ask mode"
                        .into(),
                )
            }
        }
    }
}

fn allowed_name(profile: &PermissionProfile, name: &str) -> bool {
    let PermissionProfile::Ask(p) = profile else {
        return false;
    };
    p.allowed_tools().iter().any(|t| {
        name == format!("{}_{}", p.server_name(), t) || name == format!("{}-{}", p.server_name(), t)
    })
}

/// A permission answer, plus the (untrusted, to be clipped) tool identity and decision to record.
pub fn respond(
    adapter: Adapter,
    msg: &Value,
    profile: &PermissionProfile,
    healthy: bool,
) -> Option<(Value, String, bool)> {
    if adapter == Adapter::Claude {
        let req = &msg["request"];
        if msg["type"] != "control_request" {
            return None;
        }
        let tool = req["tool_name"].as_str().unwrap_or("permission");
        let allow =
            healthy && matches!(profile, PermissionProfile::Ask(p) if p.allows_claude_tool(tool));
        let denied = PermissionProfile::Autonomous;
        let reply = crate::claude::respond(msg, if allow { profile } else { &denied })
            .unwrap_or_else(|| json!({"type":"control_response","response":{"subtype":"error","request_id":msg["request_id"],"error":"ask mode denies this request"}}));
        return Some((reply, tool.into(), allow));
    }
    let id = msg.get("id")?;
    let method = msg["method"].as_str()?;
    let params = &msg["params"];
    if adapter == Adapter::Codex {
        let meta = &params["_meta"];
        let schema = &params["requestedSchema"];
        let empty_schema = schema.is_null()
            || (schema["type"] == "object"
                && schema["properties"]
                    .as_object()
                    .is_some_and(|p| p.is_empty()));
        let allow = healthy
            && method == crate::codex::MCP_ELICITATION
            && params["serverName"] == "pacer"
            && meta["codex_approval_kind"] == "mcp_tool_call"
            && (params["mode"].is_null() || params["mode"] == "form")
            && empty_schema;
        let reply = if method == crate::codex::MCP_ELICITATION {
            json!({"id":id,"result":{"action":if allow {"accept"} else {"decline"},"content":null,"_meta":null}})
        } else {
            crate::codex::respond(msg).unwrap_or_else(
                || json!({"id":id,"error":{"code":-32000,"message":"ask mode denies user input"}}),
            )
        };
        return Some((reply, method.into(), allow));
    }
    let call = &params["toolCall"];
    let kind = match call.get("kind") {
        None | Some(Value::Null) => Some(""),
        Some(Value::String(kind)) => Some(kind.as_str()),
        _ => None,
    };
    let allow = healthy
        && method == crate::acp::PERMISSION_METHOD
        && kind.is_some_and(|kind| ["", "other"].contains(&kind))
        && ["toolName", "name", "title"]
            .iter()
            .any(|k| call[k].as_str().is_some_and(|n| allowed_name(profile, n)));
    let options = params["options"].as_array();
    let want = if allow { "allow_once" } else { "reject_once" };
    let selected = options
        .and_then(|o| o.iter().find(|o| o["kind"] == want))
        .and_then(|o| o["optionId"].as_str());
    let reply = if method != crate::acp::PERMISSION_METHOD {
        json!({"jsonrpc":"2.0","id":id,"error":{"code":-32601,"message":"ask mode does not offer file or terminal methods"}})
    } else if let Some(option) = selected {
        json!({"jsonrpc":"2.0","id":id,"result":{"outcome":{"outcome":"selected","optionId":option}}})
    } else {
        crate::acp::cancelled(id)
    };
    Some((
        reply,
        call["title"].as_str().unwrap_or(method).into(),
        allow && selected.is_some(),
    ))
}

/// Refuse managed config which thread overrides cannot replace; disable every pre-existing MCP server.
pub fn codex_config(response: &Value) -> Result<Value, String> {
    let origins = response["origins"]
        .as_object()
        .ok_or("Codex config/read returned no origins")?;
    let config = response["config"]
        .as_object()
        .ok_or("Codex config/read returned no config")?;
    for (key, origin) in origins {
        if (key.starts_with("mcp_servers.")
            || key.starts_with("features.")
            || key.starts_with("web_search"))
            && !["user", "project", "sessionFlags", "packagedDefaults"]
                .contains(&origin["name"]["type"].as_str().unwrap_or(""))
        {
            return Err(
                "Codex has a managed config layer that cannot be overridden for ask mode".into(),
            );
        }
    }
    let mut out = serde_json::Map::new();
    for feature in CODEX_FEATURES_OFF {
        out.insert(format!("features.{feature}"), json!(false));
    }
    out.insert("web_search".into(), json!("disabled"));
    if let Some(servers) = config.get("mcp_servers") {
        for name in servers
            .as_object()
            .ok_or("Codex mcp_servers is not an object")?
            .keys()
        {
            if name.is_empty()
                || !name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
            {
                return Err("Invalid Codex MCP server name".into());
            }
            out.insert(format!("mcp_servers.{name}.enabled"), json!(false));
        }
    }
    Ok(Value::Object(out))
}

pub fn assert_codex_gates(opened: &Value) -> Result<(), String> {
    let setting = |key: &str| {
        opened
            .get(key)
            .or_else(|| opened["thread"].get(key))
            .unwrap_or(&Value::Null)
    };
    if setting("approvalPolicy") != "on-request" {
        return Err("Codex ask mode requires approvalPolicy on-request".into());
    }
    let sandbox = setting("sandbox");
    let kind = sandbox
        .as_str()
        .or_else(|| sandbox["type"].as_str())
        .unwrap_or("");
    if !["read-only", "readOnly"].contains(&kind) {
        return Err("Codex ask mode requires a read-only sandbox".into());
    }
    Ok(())
}

pub fn opencode_config(system: &str, tools: bool) -> String {
    let hidden = [
        "bash", "edit", "write", "execute", "task", "grep", "glob", "list", "patch",
    ];
    let mut permissions: Vec<Value> = hidden
        .iter()
        .map(|a| json!({"action":a,"resource":"*","effect":"deny"}))
        .collect();
    permissions.push(json!({"action":"pacer_*","resource":"*","effect":"allow"}));
    let mut policies = vec![json!({"action":"tool.use","resource":"*","effect":"deny"})];
    if tools {
        policies.push(json!({"action":"tool.use","resource":"pacer_*:*","effect":"allow"}));
    }
    json!({"$schema":"https://opencode.ai/config.json","default_agent":"pacer-ask","instructions":[],"plugins":[],
        "agents":{"pacer-ask":{"description":"pacer ask mode: pacer's read tools only","mode":"primary","system":system,"permissions":permissions}},"policies":policies}).to_string()
}

#[cfg(test)]
#[path = "ask_profile_tests.rs"]
mod tests;
