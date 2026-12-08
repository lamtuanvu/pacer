//! `sessionInfo` and related read surfaces (`src/session/service.ts`).
#![allow(clippy::result_large_err)]
use pacer_config::strategy::load_strategy;
use pacer_foundation::Ctx;
use pacer_foundation::api::{Code, CoreError};
use pacer_plugin_capabilities::{CapabilityEffect, NativeOrcaStatus};
use pacer_sessions::dirs::{session_directory, session_socket};
use pacer_sessions::takeover::availability as takeover_availability;
use pacer_sessions::targets::{attach_command, valid_task_id};
use pacer_sessions::version::{
    SESSION_PROTOCOL, host_older, host_supported, negotiate, read_session_version,
};
use pacer_store::TaskStore;
use serde_json::{Value, json};
use std::path::Path;
use std::time::{Duration, Instant};

fn host_version_view(dir: &Path, current: &str) -> Value {
    let host = read_session_version(dir);
    json!({
        "pacer": host.as_ref().map(|h| json!(h.pacer.clone())).unwrap_or(Value::Null),
        "older": host_older(host.as_ref(), current),
        "supported": host_supported(host.as_ref(), current, SESSION_PROTOCOL),
    })
}

fn session_process_alive(dir: &Path) -> bool {
    let remote = dir.join("session.remote-full").exists();
    let pid_path = if remote {
        dir.join("session.bridge.pid")
    } else {
        dir.join("pid")
    };
    let Ok(text) = std::fs::read_to_string(pid_path) else {
        return false;
    };
    let Ok(pid) = text.trim().parse::<i32>() else {
        return false;
    };
    if pid <= 0 {
        return false;
    }
    #[cfg(unix)]
    {
        use nix::errno::Errno;
        use nix::sys::signal::kill;
        use nix::unistd::Pid;
        matches!(kill(Pid::from_raw(pid), None), Ok(()) | Err(Errno::EPERM))
    }
    #[cfg(not(unix))]
    {
        false
    }
}

fn load_orca_workers(ctx: &Ctx) -> Vec<Value> {
    let path = ctx.pacer_home.join("orca.json");
    let Ok(bytes) = std::fs::read(&path) else {
        return Vec::new();
    };
    let Ok(value) = serde_json::from_slice::<Value>(&bytes) else {
        return Vec::new();
    };
    value
        .get("workers")
        .and_then(Value::as_object)
        .map(|m| m.values().cloned().collect())
        .unwrap_or_default()
}

fn has_desktop(ctx: &Ctx) -> bool {
    if ctx.env.contains_key("SSH_CONNECTION")
        || ctx.env.contains_key("SSH_CLIENT")
        || ctx.env.contains_key("SSH_TTY")
    {
        return false;
    }
    cfg!(target_os = "macos")
        || ctx.env.contains_key("DISPLAY")
        || ctx.env.contains_key("WAYLAND_DISPLAY")
}

fn detect_terminal(ctx: &Ctx) -> Option<String> {
    if !has_desktop(ctx) {
        return None;
    }
    let program = ctx
        .env
        .get("TERM_PROGRAM")
        .map(|value| value.to_ascii_lowercase())
        .unwrap_or_default();
    let preset = match program.as_str() {
        "ghostty" => Some("ghostty"),
        "iterm" | "iterm.app" | "itermapp" => Some("iterm"),
        "apple_terminal" => Some("terminal-app"),
        "wezterm" => Some("wezterm"),
        "kitty" => Some("kitty"),
        "alacritty" => Some("alacritty"),
        _ => None,
    };
    if let Some(name) = preset {
        return Some(name.to_owned());
    }
    #[cfg(target_os = "macos")]
    {
        for (app, preset) in [
            ("Ghostty", "ghostty"),
            ("iTerm", "iterm"),
            ("Terminal", "terminal-app"),
        ] {
            for base in ["/Applications", "/System/Applications/Utilities"] {
                if Path::new(base).join(format!("{app}.app")).is_dir() {
                    return Some(preset.to_owned());
                }
            }
        }
    }
    if !ctx.env.contains_key("DISPLAY") && !ctx.env.contains_key("WAYLAND_DISPLAY") {
        return None;
    }
    let path = ctx.env.get("PATH").map(String::as_str).unwrap_or_default();
    for bin in [
        "ghostty",
        "wezterm",
        "kitty",
        "alacritty",
        "gnome-terminal",
        "x-terminal-emulator",
    ] {
        for dir in path.split(':').filter(|dir| !dir.is_empty()) {
            if Path::new(dir).join(bin).is_file() {
                return Some(bin.to_owned());
            }
        }
    }
    None
}

async fn orca_ready(ctx: &Ctx) -> bool {
    let path = ctx
        .env
        .get("PATH")
        .cloned()
        .or_else(|| std::env::var("PATH").ok())
        .unwrap_or_default();
    let mut selected: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    for dir in path.split(':') {
        let candidate = Path::new(dir).join("orca");
        if candidate.is_file() {
            selected.insert("orca".into(), candidate.to_string_lossy().into_owned());
            break;
        }
    }
    let Some(executable) = selected.get("orca") else {
        return false;
    };
    let Ok(mut status) = NativeOrcaStatus::prepare(
        executable,
        ctx.env.clone(),
        Instant::now() + Duration::from_secs(15),
    ) else {
        return false;
    };
    let reply = status.call("capability.orca.status", json!({})).await.ok();
    reply
        .and_then(|value| {
            value.get("runtime").and_then(|runtime| {
                (runtime.get("state").and_then(Value::as_str) == Some("ready")
                    && runtime.get("reachable").and_then(Value::as_bool) == Some(true))
                .then_some(true)
            })
        })
        .unwrap_or(false)
}

pub(crate) fn terminal_setting(ctx: &Ctx) -> Option<String> {
    let open = load_strategy(&ctx.pacer_home).ok().and_then(|strategy| {
        strategy
            .pointer("/terminal/open")
            .and_then(Value::as_str)
            .map(str::to_owned)
    });
    if let Some(value) = open {
        if value.is_empty() || value == "auto" {
            return detect_terminal(ctx);
        }
        return Some(value);
    }
    detect_terminal(ctx)
}

pub async fn session_info(
    ctx: &Ctx,
    id: &str,
    orca_live: Option<bool>,
    include_targets: bool,
) -> Result<Value, CoreError> {
    if !valid_task_id(id) {
        return Err(CoreError::new(
            Code::InvalidInput,
            "invalid session task id",
        ));
    }
    let mut store = TaskStore::open(&ctx.pacer_home)
        .map_err(|e| CoreError::new(Code::Internal, e.to_string()))?;
    let Some(task) = store
        .read(id)
        .map_err(|e| CoreError::new(Code::Internal, e.to_string()))?
    else {
        return Err(CoreError::new(
            Code::UnknownTask,
            format!("unknown task {id}"),
        ));
    };
    let attach_cli = attach_command(id)
        .map_err(|_| CoreError::new(Code::InvalidInput, "invalid session task id"))?;
    let mut info = json!({
        "takeover": takeover_availability(&task, false),
        "driving": task.pointer("/takeover/state").and_then(Value::as_str) == Some("driving"),
        "host": "none",
        "capabilities": {"snapshot": false, "control": false, "record": false, "resize": false},
        "live": false,
        "machine": task.pointer("/run/host").cloned().unwrap_or(Value::Null),
        "attempt": task.pointer("/run/attempt").cloned().unwrap_or(Value::Null),
        "cols": 120,
        "rows": 40,
        "controller": Value::Null,
        "active": Value::Null,
        "viewers": 0,
        "targets": <Vec<&str>>::new(),
        "attach": {"cli": attach_cli, "ws": format!("/v2/tasks/{id}/session")},
    });
    let worker = load_orca_workers(ctx)
        .into_iter()
        .find(|w| w.get("taskId").and_then(Value::as_str) == Some(id));
    let backend = task
        .pointer("/result/backend")
        .or_else(|| task.get("backend"))
        .and_then(Value::as_str);
    if worker.is_some() || backend == Some("orca") {
        info["host"] = json!("orca");
        if worker.as_ref().and_then(|w| w.get("terminal")).is_some() {
            info["live"] = json!(orca_live.unwrap_or(false));
        }
        if info["live"].as_bool() == Some(true) {
            info["targets"] = json!(["orca"]);
        }
        return Ok(info);
    }
    let Some(dir) = session_directory(ctx, id)? else {
        return Ok(info);
    };
    if !dir.join("session.log").exists() && !dir.join("session.ckpt").exists() {
        return Ok(info);
    }
    info["host"] = json!("builtin");
    info["capabilities"] =
        json!({"snapshot": true, "control": true, "record": true, "resize": true});
    let current =
        std::env::var("PACER_VERSION").unwrap_or_else(|_| env!("CARGO_PKG_VERSION").into());
    info["hostVersion"] = host_version_view(&dir, &current);
    let state = std::fs::read_to_string(dir.join("session.state"))
        .ok()
        .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
        .unwrap_or(json!({}));
    let ckpt = std::fs::read_to_string(dir.join("session.ckpt"))
        .ok()
        .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
        .unwrap_or(json!({}));
    info["cols"] = json!(
        state["cols"]
            .as_u64()
            .or(ckpt["cols"].as_u64())
            .unwrap_or(120)
    );
    info["rows"] = json!(
        state["rows"]
            .as_u64()
            .or(ckpt["rows"].as_u64())
            .unwrap_or(40)
    );
    let socket = session_socket(&dir);
    info["live"] =
        json!(socket.exists() && !dir.join("exit").exists() && session_process_alive(&dir));
    let minor = negotiate(
        read_session_version(&dir).map(|v| v.versions),
        SESSION_PROTOCOL,
    );
    if let Some(minor) = minor {
        info["sessionMinor"] = json!(minor);
        let shared = minor >= 2;
        if info["live"].as_bool() == Some(true)
            && !shared
            && let Some(c) = state.get("controller").and_then(Value::as_str)
        {
            info["controller"] = json!(c);
        }
        if info["live"].as_bool() == Some(true)
            && let Some(a) = state.get("active").and_then(Value::as_str)
        {
            info["active"] = json!(a);
        }
        if info["live"].as_bool() == Some(true) {
            let viewers = state["viewers"].as_u64().unwrap_or(0).min(16);
            info["viewers"] = json!(viewers);
        }
    }
    info["targets"] = json!(["here"]);
    if !include_targets {
        return Ok(info);
    }
    let mut targets = vec!["here"];
    if info["live"].as_bool() == Some(true) {
        targets.insert(0, "app");
    }
    if orca_ready(ctx).await {
        targets.push("orca");
    }
    if terminal_setting(ctx).is_some() {
        targets.push("terminal");
    }
    if ctx.env.contains_key("TMUX") {
        targets.push("tmux");
    }
    info["targets"] = json!(targets);
    Ok(info)
}
