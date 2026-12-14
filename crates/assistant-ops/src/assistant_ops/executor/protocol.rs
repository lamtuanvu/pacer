//! Ask handshakes use the S1 wire constructors and decoders, with ask-only gates and MCP injection.
use super::super::backend::Fact;
use super::{
    Prepared,
    process::{Pipe, error},
};
use pacer_agents::{
    acp,
    ask_profile::{self, Adapter},
    claude,
};
use pacer_foundation::api::{Code, CoreError};
use serde_json::{Value, json};
use std::time::{Duration, Instant};

const UNAVAILABLE: &str = "Your pacer read tools are unavailable in this session. Answer only from the pacer digest and the conversation. Do not invent tool results or try to use tools.";
const RESEEDED: &str =
    "The agent could not resume its session. Continuing from pacer's conversation transcript.";

pub(super) fn plain_session(value: &Value) -> Option<String> {
    value
        .as_str()
        .filter(|s| {
            !s.is_empty()
                && s.len() <= 512
                && !s.chars().any(|c| c.is_control() || c.is_whitespace())
        })
        .map(str::to_owned)
}

fn names(v: &Value) -> Vec<String> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect()
}
fn model_entries(v: &Value, id: &str, label: &str) -> Vec<Value> {
    v.as_array()
        .into_iter()
        .flatten()
        .take(1024)
        .filter(|v| v[id] != "default" && v["hidden"] != true)
        .map(|v| json!({"id":v[id],"name":v[label]}))
        .collect()
}

async fn control(pipe: &mut Pipe, subtype: &str, body: Value) -> Result<Value, CoreError> {
    let id = format!("ask-{subtype}");
    let mut request = body;
    request["subtype"] = json!(subtype);
    pipe.send(claude::control_request(&id, request)).await?;
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let msg = pipe.next().await?;
            let response = &msg["response"];
            if msg["type"] == "control_response" && response["request_id"] == id {
                if response["subtype"] != "success" {
                    return Err(error("Claude refused the control request."));
                }
                return Ok(response["response"].clone());
            }
        }
    })
    .await
    .map_err(|_| error("Claude did not answer the control request."))?
}

fn claude_healthy(status: &Value, expected: &[String]) -> bool {
    let servers = status
        .get("mcpServers")
        .or_else(|| status.get("servers"))
        .or_else(|| status.get("mcp_servers"))
        .and_then(Value::as_array);
    let Some(servers) = servers.filter(|s| s.len() == 1) else {
        return false;
    };
    let server = &servers[0];
    if server["name"] != "pacer" || server["status"] != "connected" {
        return false;
    }
    let tools = status
        .get("tools")
        .or_else(|| status.get("toolNames"))
        .or_else(|| server.get("tools"))
        .or_else(|| server.get("toolNames"));
    let Some(list) = tools.and_then(Value::as_array) else {
        return false;
    };
    let tools: Vec<_> = list
        .iter()
        .filter_map(|t| t.as_str().or_else(|| t["name"].as_str()))
        .map(|t| t.strip_prefix("mcp__pacer__").unwrap_or(t))
        .collect();
    tools.len() == expected.len() && expected.iter().all(|t| tools.contains(&t.as_str()))
}

pub(super) async fn run(
    pipe: &mut Pipe,
    plan: &Prepared,
    session: Option<&str>,
) -> Result<(), CoreError> {
    match pipe.adapter {
        Adapter::Claude => run_claude(pipe, plan, session).await,
        Adapter::Codex => run_codex(pipe, plan, session).await,
        Adapter::Acp => run_acp(pipe, plan, session).await,
    }
}

async fn run_claude(pipe: &mut Pipe, p: &Prepared, session: Option<&str>) -> Result<(), CoreError> {
    let init = control(pipe, "initialize", json!({"hooks":{}})).await?;
    pipe.io.fact(Fact::Models(model_entries(
        &init["models"],
        "value",
        "displayName",
    )));
    // The command's version was checked before launch. The CLI must also promise its interrupt protocol.
    ask_profile::supported(
        Adapter::Claude,
        Some(&p.version),
        &names(&init["capabilities"]),
    )
    .map_err(error)?;
    if p.tools {
        let until = Instant::now() + Duration::from_secs(15);
        while Instant::now() < until {
            let Ok(status) = control(pipe, "mcp_status", json!({})).await else {
                break;
            };
            if claude_healthy(&status, &p.tools_names) {
                pipe.healthy = true;
                break;
            }
            let pending = status["mcpServers"].as_array().is_some_and(|s| {
                s.iter().any(|s| {
                    ["pending", "connecting"].contains(&s["status"].as_str().unwrap_or(""))
                })
            });
            if !pending {
                break;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        if !pipe.healthy {
            return Err(CoreError::new(
                Code::Unavailable,
                "Claude's pacer MCP tools are unavailable.",
            ));
        }
    }
    let prompt = if session.is_some() {
        &p.question
    } else {
        &p.seeded
    };
    let prompt = if p.tools && !pipe.healthy {
        format!("{UNAVAILABLE}\n\n{prompt}")
    } else {
        prompt.clone()
    };
    pipe.capture();
    pipe.send(claude::user_message(&prompt)).await?;
    let mut saw_init = false;
    while !pipe.ended {
        let msg = pipe.next().await?;
        if msg["type"] == "system" && msg["subtype"] == "init" {
            saw_init = true;
            if msg["claude_code_version"] != p.version {
                return Err(error("Claude changed version during the turn."));
            }
            ask_profile::supported(
                Adapter::Claude,
                Some(&p.version),
                &names(&msg["capabilities"]),
            )
            .map_err(error)?;
            if msg["permissionMode"] != "dontAsk" {
                return Err(error("Claude did not keep the ask permission mode."));
            }
            let reported_cwd = msg["cwd"].as_str().unwrap_or("");
            if reported_cwd != p.cwd.to_string_lossy()
                && p.cwd
                    .canonicalize()
                    .ok()
                    .is_none_or(|cwd| cwd.to_string_lossy() != reported_cwd)
            {
                return Err(error("Claude did not keep the isolated working directory."));
            }
            let listed = msg["tools"]
                .as_array()
                .ok_or_else(|| error("Claude reported no tool surface."))?;
            let expected: Vec<String> = if p.tools {
                p.tools_names
                    .iter()
                    .map(|t| format!("mcp__pacer__{t}"))
                    .collect()
            } else {
                Vec::new()
            };
            if listed.len() != expected.len()
                || expected.iter().any(|t| !listed.iter().any(|v| v == t))
            {
                return Err(error("Claude did not report exactly the issued ask tools."));
            }
            let servers = msg["mcp_servers"]
                .as_array()
                .ok_or_else(|| error("Claude reported no MCP surface."))?;
            if p.tools {
                if servers.len() != 1 || servers[0]["name"] != "pacer" {
                    return Err(error("Claude reported an unexpected MCP server."));
                }
                if servers[0]["status"] != "connected" {
                    pipe.healthy = false;
                    return Err(CoreError::new(
                        Code::Unavailable,
                        "Claude's pacer MCP tools are unavailable.",
                    ));
                }
            } else if !servers.is_empty() {
                return Err(error("Claude's digest-only surface was not empty."));
            }
            if msg["slash_commands"]
                .as_array()
                .is_none_or(|s| !s.is_empty())
                || msg["skills"].as_array().is_some_and(|s| !s.is_empty())
            {
                return Err(error("Claude reported external instructions in ask mode."));
            }
            let plugins = msg["plugins"]
                .as_array()
                .ok_or_else(|| error("Claude reported no plugin surface."))?;
            if plugins.iter().any(|p| {
                p["path"] != "builtin"
                    || !p["source"]
                        .as_str()
                        .and_then(|s| s.strip_suffix("@builtin"))
                        .is_some_and(|s| {
                            !s.is_empty()
                                && s.starts_with(|c: char| {
                                    c.is_ascii_lowercase() || c.is_ascii_digit()
                                })
                                && s.bytes().all(|b| {
                                    b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'
                                })
                        })
            }) {
                return Err(error("Claude reported an external plugin in ask mode."));
            }
            pipe.session = plain_session(&msg["session_id"]);
        }
    }
    if !saw_init {
        return Err(error("Claude stream-json init event was missing."));
    }
    pipe.io.fact(Fact::Answered);
    // The grant is closed before post-answer metadata is requested. Requests remain denied after result.
    let context = tokio::time::timeout(
        Duration::from_millis(1500),
        control(pipe, "get_context_usage", json!({})),
    )
    .await;
    match context {
        Ok(Err(error)) if error.code == Code::NotAllowed => return Err(error),
        Ok(Ok(raw)) => {
            if let (Some(used), Some(max)) =
                (raw["totalTokens"].as_f64(), raw["maxTokens"].as_f64())
            {
                pipe.io.fact(Fact::Context { used, max });
            }
        }
        _ => {}
    }
    Ok(())
}

fn codex_healthy(raw: &Value) -> bool {
    raw["data"].as_array().is_some_and(|rows| {
        rows.iter().any(|s| {
            s["name"] == "pacer"
                && s["runtimeStatus"] == "connected"
                && (s["tools"].as_array().is_some_and(|t| !t.is_empty())
                    || s["tools"].as_object().is_some_and(|t| !t.is_empty()))
        })
    })
}

async fn run_codex(pipe: &mut Pipe, p: &Prepared, session: Option<&str>) -> Result<(), CoreError> {
    let init = pipe.request("initialize", json!({"clientInfo":{"name":"pacer-assistant","version":"1"},"capabilities":{"experimentalApi":true}})).await?;
    let actual = init["userAgent"]
        .as_str()
        .and_then(|s| s.strip_prefix("codex_cli_rs/"))
        .and_then(|s| s.split_whitespace().next());
    ask_profile::supported(Adapter::Codex, actual, &["experimentalApi".into()]).map_err(error)?;
    pipe.send(json!({"method":"initialized"})).await?;
    let raw = pipe.request("config/read", json!({"cwd":p.cwd})).await?;
    let base_config = ask_profile::codex_config(&raw).map_err(error)?;
    let settings = |tools: bool| {
        let mut config = base_config.clone();
        if tools {
            config["mcp_servers.pacer.command"] = json!(p.mcp_command);
            config["mcp_servers.pacer.args"] = json!(["mcp", "--assistant"]);
            config["mcp_servers.pacer.env"] = json!(p.mcp_env);
            config["mcp_servers.pacer.enabled"] = json!(true);
        }
        json!({"cwd":p.cwd,"approvalPolicy":"on-request","approvalsReviewer":"user","sandbox":"read-only","config":config,"model":p.model,"developerInstructions":p.system})
    };
    let mut prompt = if session.is_some() {
        p.question.clone()
    } else {
        p.seeded.clone()
    };
    let mut opened = None;
    if let Some(id) = session {
        let mut params = settings(p.tools);
        params["threadId"] = json!(id);
        params["excludeTurns"] = json!(true);
        match pipe.request("thread/resume", params).await {
            Ok(raw) => {
                ask_profile::assert_codex_gates(&raw).map_err(error)?;
                opened = Some(raw);
            }
            Err(_) => {
                prompt = p.seeded.clone();
                pipe.io.fact(Fact::Notice(RESEEDED.into()));
            }
        }
    }
    let opened = match opened {
        Some(raw) => raw,
        None => pipe.request("thread/start", settings(p.tools)).await?,
    };
    ask_profile::assert_codex_gates(&opened).map_err(error)?;
    pipe.session =
        plain_session(&opened["thread"]["id"]).or_else(|| plain_session(&opened["threadId"]));
    if pipe.session.is_none() {
        return Err(error("Codex returned no thread id."));
    }
    if p.tools {
        pipe.healthy = pipe
            .request("mcpServerStatus/list", json!({}))
            .await
            .is_ok_and(|raw| codex_healthy(&raw));
        if !pipe.healthy {
            pipe.io.fact(Fact::Notice(
                "Pacer read tools are unavailable; answering from the digest only.".into(),
            ));
            let raw = pipe.request("thread/start", settings(false)).await?;
            ask_profile::assert_codex_gates(&raw).map_err(error)?;
            pipe.session = plain_session(&raw["thread"]["id"]);
            prompt = format!("{UNAVAILABLE}\n\n{}", p.seeded);
        }
    }
    let thread = pipe
        .session
        .clone()
        .ok_or_else(|| error("Codex returned no thread id."))?;
    pipe.capture();
    let started = pipe
        .request(
            "turn/start",
            json!({"threadId":thread,"input":[{"type":"text","text":prompt}]}),
        )
        .await?;
    pipe.turn = plain_session(&started["turn"]["id"]);
    while !pipe.ended {
        pipe.next().await?;
    }
    pipe.io.fact(Fact::Answered);
    if let Ok(Ok(models)) = tokio::time::timeout(
        Duration::from_millis(1500),
        pipe.request("model/list", json!({"limit":100})),
    )
    .await
    {
        pipe.io.fact(Fact::Models(model_entries(
            &models["data"],
            "model",
            "displayName",
        )));
    }
    Ok(())
}

fn acp_healthy(raw: &Value, names: &[String]) -> bool {
    let meta = &raw["_meta"];
    if meta["mcpHealthy"] == false || meta.get("mcpError").is_some() {
        return false;
    }
    meta.get("mcpTools")
        .or_else(|| meta.get("opencode/mcpTools"))
        .and_then(Value::as_array)
        .is_some_and(|tools| {
            tools.iter().any(|t| {
                t.as_str()
                    .is_some_and(|t| names.iter().any(|n| t == format!("pacer_{n}")))
            })
        })
}

async fn run_acp(pipe: &mut Pipe, p: &Prepared, session: Option<&str>) -> Result<(), CoreError> {
    let init = pipe.request("initialize", acp::initialize_params()).await?;
    if init["protocolVersion"] != 1 || !init["agentCapabilities"].is_object() {
        return Err(error("Unsupported ACP capabilities."));
    }
    ask_profile::supported(
        Adapter::Acp,
        init["agentInfo"]["version"].as_str(),
        &["acp:1".into()],
    )
    .map_err(error)?;
    let servers = if p.tools {
        json!([{"name":"pacer","command":p.mcp_command,"args":["mcp","--assistant"],"env":p.mcp_env.iter().map(|(name,value)| json!({"name":name,"value":value})).collect::<Vec<_>>() }])
    } else {
        json!([])
    };
    let params = json!({"cwd":p.cwd,"mcpServers":servers});
    let mut opened = None;
    if let Some(session) = session {
        let mut load = params.clone();
        load["sessionId"] = json!(session);
        if init["agentCapabilities"]["loadSession"] == true {
            match pipe.request("session/load", load).await {
                Ok(mut raw) => {
                    raw["sessionId"] = json!(session);
                    opened = Some(raw);
                }
                Err(_) => pipe.io.fact(Fact::Notice(RESEEDED.into())),
            }
        } else {
            pipe.io.fact(Fact::Notice(RESEEDED.into()));
        }
    }
    let raw = match opened {
        Some(raw) => raw,
        None => pipe.request("session/new", params).await?,
    };
    pipe.session = plain_session(&raw["sessionId"]);
    pipe.healthy = p.tools && acp_healthy(&raw, &p.tools_names);
    // Never spawn a second health-check child carrying the turn's grant. Explicit reporting is required.
    let mut prompt = p.seeded.clone(); // opencode load does not rehydrate across a new process.
    if p.tools && !pipe.healthy {
        pipe.io.fact(Fact::Notice(
            "Pacer read tools are unavailable; answering from the digest only.".into(),
        ));
        let raw = pipe
            .request("session/new", json!({"cwd":p.cwd,"mcpServers":[]}))
            .await?;
        pipe.session = plain_session(&raw["sessionId"]);
        prompt = format!("{UNAVAILABLE}\n\n{prompt}");
    }
    let session = pipe
        .session
        .clone()
        .ok_or_else(|| error("ACP returned no session id."))?;
    if let Some(model) = &p.model {
        let raw = pipe
            .request(
                "session/set_config_option",
                json!({"sessionId":session,"configId":"model","value":model}),
            )
            .await?;
        if !raw["configOptions"].as_array().is_some_and(|o| {
            o.iter()
                .any(|o| o["id"] == "model" && o["currentValue"] == *model)
        }) {
            return Err(error("ACP did not select the requested model."));
        }
    }
    pipe.capture();
    let raw = pipe
        .request(
            "session/prompt",
            json!({"sessionId":session,"prompt":[{"type":"text","text":prompt}]}),
        )
        .await?;
    if !pipe.ended {
        return Err(CoreError::new(
            Code::PluginRefused,
            "ACP returned no completed turn.",
        ));
    }
    if !matches!(raw["stopReason"].as_str(), Some("end_turn" | "max_tokens")) {
        return Err(error("ACP did not complete its answer."));
    }
    pipe.io.fact(Fact::Answered);
    Ok(())
}
