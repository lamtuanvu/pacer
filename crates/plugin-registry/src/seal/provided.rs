//! Port of `sealProvided` (`src/plugins/native-call-authority.ts`).
#![allow(clippy::expect_used)] // Static regex patterns; compile failure is immediate.

use crate::registry::{capability_denied, invalid_input};
use pacer_foundation::api::CoreError;
use regex::Regex;
use serde_json::{Value, json};
use std::{
    path::{Component, Path},
    sync::OnceLock,
};

const CODEX_LIVE_ARGV: &[&str] = &["codex", "-s", "read-only", "-a", "never", "app-server"];
const ORCA_PROVIDER: &str = "pacer-exec-orca";

pub(crate) fn is_exact_issued_path(scope: &str) -> bool {
    static GLOB: OnceLock<Regex> = OnceLock::new();
    let glob = GLOB.get_or_init(|| Regex::new(r"[*?\[{]").expect("glob pattern"));
    if scope.is_empty()
        || scope.len() > 4096
        || scope.contains('\0')
        || scope.contains('$')
        || glob.is_match(scope)
        || !Path::new(scope).is_absolute()
    {
        return false;
    }
    !Path::new(scope)
        .components()
        .any(|c| matches!(c, Component::CurDir | Component::ParentDir))
}

pub(crate) fn is_exact_http_host(scope: &str) -> bool {
    static HOST: OnceLock<Regex> = OnceLock::new();
    let host = HOST.get_or_init(|| {
        Regex::new(r"^[A-Za-z0-9](?:[A-Za-z0-9.-]*[A-Za-z0-9])?$").expect("http host")
    });
    !scope.is_empty()
        && scope.len() <= 253
        && !scope.contains('*')
        && !scope.contains('/')
        && host.is_match(scope)
}

fn absolute_resource_path(path: &str) -> Result<String, CoreError> {
    if !is_exact_issued_path(path) {
        return Err(capability_denied(
            "call resource path is not an exact absolute path",
        ));
    }
    Ok(Path::new(path).to_path_buf().to_string_lossy().into_owned())
}

fn seal_codex_live(command: &Value, account_home: Option<&str>) -> Result<(), CoreError> {
    let argv = command["argv"]
        .as_array()
        .ok_or_else(|| invalid_input("argv"))?;
    let first = argv
        .first()
        .and_then(Value::as_str)
        .and_then(|p| Path::new(p).file_name())
        .and_then(|n| n.to_str());
    if first != Some(CODEX_LIVE_ARGV[0])
        || argv
            .iter()
            .skip(1)
            .map(|v| v.as_str().unwrap_or_default())
            .collect::<Vec<_>>()
            != CODEX_LIVE_ARGV[1..]
    {
        return Err(capability_denied(
            "Codex live command was not issued for this account",
        ));
    }
    let Some(home) = account_home else {
        return Err(capability_denied(
            "Codex live command was not issued for this account",
        ));
    };
    if !Path::new(home).is_absolute()
        || command
            .get("env")
            .and_then(|e| e.get("CODEX_HOME"))
            .and_then(Value::as_str)
            != Some(home)
        || command.get("cwd").is_some()
        || command.get("secretEnv").is_some()
        || command.get("stdin").is_some()
        || command
            .get("timeoutMs")
            .and_then(Value::as_u64)
            .unwrap_or(0)
            > 15_000
    {
        return Err(capability_denied(
            "Codex live command was not issued for this account",
        ));
    }
    Ok(())
}

fn seal_host_operation(resource: &Value) -> Result<Value, CoreError> {
    let alias = resource["alias"]
        .as_str()
        .ok_or_else(|| invalid_input("host alias"))?;
    static ALIAS: OnceLock<Regex> = OnceLock::new();
    let re = ALIAS.get_or_init(|| {
        Regex::new(r"^[a-z0-9](?:[a-z0-9-]{0,62}[a-z0-9])?$").expect("host alias pattern")
    });
    if !re.is_match(alias) {
        return Err(invalid_input("host alias"));
    }
    let fingerprint = resource["hostFingerprint"]
        .as_str()
        .filter(|s| !s.is_empty() && s.len() <= 128)
        .ok_or_else(|| invalid_input("host fingerprint"))?;
    static SCRIPT: OnceLock<Regex> = OnceLock::new();
    let script_re = SCRIPT.get_or_init(|| Regex::new(r"^[A-Z][A-Z0-9_]{0,31}$").expect("script"));
    let script = resource["script"]
        .as_str()
        .filter(|s| script_re.is_match(s))
        .ok_or_else(|| invalid_input("host script"))?;
    let args = resource["args"]
        .as_array()
        .ok_or_else(|| invalid_input("host args"))?;
    if args
        .iter()
        .any(|arg| arg.as_str().is_none_or(|s| s.is_empty() || s.len() > 512))
    {
        return Err(invalid_input("host args"));
    }
    let timeout = resource["timeoutMs"].as_u64().unwrap_or(0);
    let max_bytes = resource["maxBytes"].as_u64().unwrap_or(0);
    if !(timeout > 0 && timeout <= 120_000) {
        return Err(invalid_input("host timeoutMs"));
    }
    if !(max_bytes > 0 && max_bytes <= 524_288) {
        return Err(invalid_input("host maxBytes"));
    }
    Ok(json!({
        "alias": alias,
        "hostFingerprint": fingerprint,
        "script": script,
        "args": args,
        "timeoutMs": timeout,
        "maxBytes": max_bytes,
    }))
}

pub(crate) fn seal_provided(
    resources: &Value,
    grants: &[String],
    account_home: Option<&str>,
) -> Result<Value, CoreError> {
    let reads = resources
        .get("reads")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let commands = resources
        .get("commands")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if !reads.is_empty() && !grants.iter().any(|g| g == "fs.read") {
        return Err(capability_denied("fs.read is not granted"));
    }
    if !commands.is_empty() && !grants.iter().any(|g| g == "process.spawn") {
        return Err(capability_denied("process.spawn is not granted"));
    }
    if resources.get("http").is_some() && !grants.iter().any(|g| g == "net.http") {
        return Err(capability_denied("net.http is not granted"));
    }
    if resources
        .get("writes")
        .and_then(Value::as_array)
        .is_some_and(|w| !w.is_empty())
    {
        return Err(capability_denied(
            "call_authority does not issue write resources in this slice",
        ));
    }
    if resources
        .get("hosts")
        .and_then(Value::as_array)
        .is_some_and(|h| !h.is_empty())
        && !grants.iter().any(|g| g == "hosts")
    {
        return Err(capability_denied("hosts is not granted"));
    }

    let mut out_reads = Vec::new();
    for read in reads {
        let kind = read["kind"]
            .as_str()
            .ok_or_else(|| invalid_input("read kind"))?;
        if kind != "file" && kind != "codex-logs" {
            return Err(invalid_input("unsupported read resource kind"));
        }
        out_reads.push(json!({
            "path": absolute_resource_path(read["path"].as_str().unwrap_or_default())?,
            "kind": kind,
        }));
    }

    let mut out_commands = Vec::new();
    for command in commands {
        let argv = command["argv"]
            .as_array()
            .ok_or_else(|| invalid_input("argv"))?;
        if argv.is_empty() {
            return Err(invalid_input("command argv required"));
        }
        let first = argv[0].as_str().unwrap_or_default();
        if !is_exact_issued_path(first) {
            return Err(capability_denied(
                "process command argv[0] must be an exact absolute path",
            ));
        }
        let _ = absolute_resource_path(first)?;
        let timeout = command["timeoutMs"].as_u64().unwrap_or(0);
        if !(timeout > 0 && timeout <= 600_000) {
            return Err(invalid_input("command timeoutMs out of range"));
        }
        if let Some(mode) = command.get("mode")
            && mode.as_str() != Some("codex-live")
        {
            return Err(capability_denied(&format!(
                "process mode {} is not carried by the native call authority",
                mode
            )));
        }
        if command.get("mode").and_then(Value::as_str) == Some("codex-live") {
            seal_codex_live(&command, account_home)?;
        }
        let mut row = json!({
            "argv": argv,
            "timeoutMs": timeout,
        });
        if let Some(mode) = command.get("mode") {
            row["mode"] = mode.clone();
        }
        if let Some(cwd) = command.get("cwd").and_then(Value::as_str) {
            row["cwd"] = Value::String(absolute_resource_path(cwd)?);
        }
        if let Some(env) = command.get("env") {
            row["env"] = env.clone();
        }
        if let Some(stdin) = command.get("stdin") {
            row["stdin"] = stdin.clone();
        }
        if command
            .get("suppressOutput")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            row["suppressOutput"] = Value::Bool(true);
        }
        out_commands.push(row);
    }

    let mut out = json!({
        "reads": out_reads,
        "writes": [],
        "commands": out_commands,
        "hosts": [],
    });

    if let Some(http) = resources.get("http") {
        let hosts: Vec<String> = http["hosts"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .filter(|h| is_exact_http_host(h))
            .map(str::to_owned)
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect();
        if hosts.is_empty() {
            return Err(invalid_input("http hosts required"));
        }
        let mut http_out = json!({ "hosts": hosts });
        if let Some(origins) = http.get("origins").and_then(Value::as_array)
            && !origins.is_empty()
        {
            http_out["origins"] = Value::Array(origins.clone());
        }
        out["http"] = http_out;
    }

    let mut out_hosts = Vec::new();
    if let Some(hosts) = resources.get("hosts").and_then(Value::as_array) {
        for host in hosts {
            out_hosts.push(seal_host_operation(host)?);
        }
    }
    out["hosts"] = Value::Array(out_hosts);

    if let Some(row) = resources.get("worktree") {
        if !grants.iter().any(|g| g == "worktree") {
            return Err(capability_denied("worktree is not granted"));
        }
        let task_id = row["taskId"]
            .as_str()
            .filter(|s| !s.is_empty() && s.len() <= 128);
        let attempt = row["attempt"]
            .as_u64()
            .filter(|n| *n > 0 && *n <= 1_000_000);
        static SHA: OnceLock<Regex> = OnceLock::new();
        let sha = SHA.get_or_init(|| Regex::new(r"^[a-f0-9]{40}(?:[a-f0-9]{24})?$").expect("sha"));
        let base_sha = row["baseSha"]
            .as_str()
            .filter(|s| sha.is_match(s))
            .ok_or_else(|| invalid_input("worktree baseSha"))?;
        let (Some(task_id), Some(attempt)) = (task_id, attempt) else {
            return Err(invalid_input("worktree taskId"));
        };
        out["worktree"] = json!({
            "taskId": task_id,
            "attempt": attempt,
            "baseSha": base_sha,
        });
    }

    if let Some(row) = resources.get("executorClaim") {
        if !grants.iter().any(|g| g == "process.spawn") {
            return Err(capability_denied("process.spawn is not granted"));
        }
        out["executorClaim"] = seal_executor_claim(row)?;
    }

    if let Some(row) = resources.get("orcaAttempt") {
        if !grants.iter().any(|g| g == "orca") {
            return Err(capability_denied("orca is not granted"));
        }
        out["orcaAttempt"] = seal_orca_attempt(row)?;
    }
    if let Some(row) = resources.get("orcaLive") {
        if !grants.iter().any(|g| g == "orca") {
            return Err(capability_denied("orca is not granted"));
        }
        out["orcaLive"] = seal_orca_live(row)?;
    }

    Ok(out)
}

fn seal_executor_claim(row: &Value) -> Result<Value, CoreError> {
    let task_id = row["taskId"]
        .as_str()
        .filter(|s| !s.is_empty() && s.len() <= 128);
    let attempt = row["attempt"]
        .as_u64()
        .filter(|n| *n > 0 && *n <= 1_000_000);
    let provider_id = row["providerId"]
        .as_str()
        .filter(|s| !s.is_empty() && s.len() <= 128);
    let executor = row["executor"]
        .as_str()
        .filter(|s| !s.is_empty() && s.len() <= 128);
    let launch = &row["launch"];
    let argv = launch["argv"]
        .as_array()
        .ok_or_else(|| invalid_input("argv"))?;
    if argv.is_empty() || argv.len() > 32 {
        return Err(invalid_input("executorClaim launch argv"));
    }
    for arg in argv {
        let Some(text) = arg.as_str() else {
            return Err(invalid_input("executorClaim argv"));
        };
        if text.is_empty() || text.contains('\0') || text.len() > 4096 {
            return Err(invalid_input("executorClaim argv"));
        }
    }
    let _ = absolute_resource_path(launch["executable"].as_str().unwrap_or_default())?;
    let cwd = absolute_resource_path(launch["cwd"].as_str().unwrap_or_default())?;
    let executable = absolute_resource_path(launch["executable"].as_str().unwrap_or_default())?;
    let env_obj = launch
        .get("env")
        .and_then(Value::as_object)
        .ok_or_else(|| invalid_input("executorClaim env"))?;
    let mut env = serde_json::Map::new();
    for (key, value) in env_obj {
        let Some(text) = value.as_str() else {
            return Err(invalid_input("executorClaim env"));
        };
        if key.contains('\0') || text.contains('\0') {
            return Err(invalid_input("executorClaim env"));
        }
        env.insert(key.clone(), Value::String(text.into()));
    }
    let (Some(task_id), Some(attempt), Some(provider_id), Some(executor)) =
        (task_id, attempt, provider_id, executor)
    else {
        return Err(invalid_input("executorClaim taskId"));
    };
    let mut launch_out = json!({
        "argv": argv,
        "cwd": cwd,
        "executable": executable,
        "env": env,
    });
    if let Some(stdin) = launch.get("stdin") {
        let Some(text) = stdin.as_str() else {
            return Err(invalid_input("executorClaim stdin"));
        };
        if text.len() > 262144 {
            return Err(invalid_input("executorClaim stdin"));
        }
        launch_out["stdin"] = Value::String(text.into());
    }
    if let Some(session) = launch.get("session") {
        if session.as_str() != Some("interactive") {
            return Err(invalid_input("executorClaim session"));
        }
        launch_out["session"] = session.clone();
    }
    if let Some(umask) = launch.get("umask") {
        launch_out["umask"] = umask.clone();
    }
    if let Some(keep) = launch.get("keepColor") {
        launch_out["keepColor"] = keep.clone();
    }
    if let Some(files) = launch.get("files").and_then(Value::as_array) {
        let mut out_files = Vec::new();
        for file in files {
            let name = file["name"]
                .as_str()
                .filter(|s| !s.is_empty() && s.len() <= 128);
            let content = file["content"].as_str().filter(|s| s.len() <= 262144);
            let mode = file["mode"].as_u64().filter(|m| *m > 0 && *m <= 0o777);
            let (Some(name), Some(content), Some(mode)) = (name, content, mode) else {
                return Err(invalid_input("executorClaim file"));
            };
            out_files.push(json!({ "name": name, "content": content, "mode": mode }));
        }
        launch_out["files"] = Value::Array(out_files);
    }
    Ok(json!({
        "taskId": task_id,
        "attempt": attempt,
        "providerId": provider_id,
        "executor": executor,
        "launch": launch_out,
    }))
}

fn seal_orca_attempt(row: &Value) -> Result<Value, CoreError> {
    if row["providerId"].as_str() != Some(ORCA_PROVIDER) {
        return Err(capability_denied("orcaAttempt provider identity"));
    }
    static SESSION: OnceLock<Regex> = OnceLock::new();
    let session_re = SESSION.get_or_init(|| {
        Regex::new(r"^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$").expect("uuid")
    });
    let task_id = row["taskId"]
        .as_str()
        .filter(|s| !s.is_empty() && s.len() <= 128);
    let attempt = row["attempt"]
        .as_u64()
        .filter(|n| *n > 0 && *n <= 1_000_000);
    let executor = row["executor"]
        .as_str()
        .filter(|s| !s.is_empty() && s.len() <= 128);
    let session = row["session"]
        .as_str()
        .filter(|s| session_re.is_match(s))
        .ok_or_else(|| invalid_input("orca session"))?;
    let (Some(task_id), Some(attempt), Some(executor)) = (task_id, attempt, executor) else {
        return Err(invalid_input("orca taskId"));
    };
    Ok(json!({
        "taskId": task_id,
        "attempt": attempt,
        "providerId": ORCA_PROVIDER,
        "executor": executor,
        "session": session,
    }))
}

fn seal_orca_live(row: &Value) -> Result<Value, CoreError> {
    if row["providerId"].as_str() != Some(ORCA_PROVIDER) {
        return Err(capability_denied("orcaLive provider identity"));
    }
    let task_id = row["taskId"]
        .as_str()
        .filter(|s| !s.is_empty() && s.len() <= 128);
    let attempt = row["attempt"]
        .as_u64()
        .filter(|n| *n > 0 && *n <= 1_000_000);
    let worker = row["worker"]
        .as_str()
        .filter(|s| !s.is_empty() && s.len() <= 256);
    let terminal = row["terminal"]
        .as_str()
        .filter(|s| !s.is_empty() && s.len() <= 256);
    let action = row["action"]
        .as_str()
        .filter(|a| *a == "stop" || *a == "inspect");
    let (Some(task_id), Some(attempt), Some(worker), Some(terminal), Some(action)) =
        (task_id, attempt, worker, terminal, action)
    else {
        return Err(invalid_input("orca live action"));
    };
    if let Some(incarnation) = row.get("incarnation") {
        let Some(text) = incarnation.as_str() else {
            return Err(invalid_input("orca incarnation"));
        };
        if text.len() > 256 {
            return Err(invalid_input("orca incarnation"));
        }
    }
    if let Some(why) = row.get("why") {
        let Some(text) = why.as_str() else {
            return Err(invalid_input("orca why"));
        };
        if text.len() > 4096 {
            return Err(invalid_input("orca why"));
        }
    }
    let mut out = json!({
        "taskId": task_id,
        "attempt": attempt,
        "providerId": ORCA_PROVIDER,
        "worker": worker,
        "terminal": terminal,
        "action": action,
    });
    if let Some(incarnation) = row.get("incarnation").and_then(Value::as_str)
        && !incarnation.is_empty()
    {
        out["incarnation"] = Value::String(incarnation.into());
    }
    if let Some(why) = row.get("why").and_then(Value::as_str)
        && !why.is_empty()
    {
        out["why"] = Value::String(why.into());
    }
    Ok(out)
}
