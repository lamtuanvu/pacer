//! Call authority seals (`nativeIssueCallAuthority`, `callNativeOwner`).

mod contexts;
mod provided;

#[cfg(test)]
mod tests;

use crate::{
    registry::{plugin_unavailable, InnerEntry, PluginRegistry},
    spawn::spawn_spec,
    states::enabled,
};
use pacer_foundation::{api::CoreError, Ctx};
use pacer_plugin_capabilities::minimal_environment;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use uuid::Uuid;

const OBSERVATION_METHODS: &[&str] = &["diagnostic.ping", "policy.before"];
const RESULT_CHUNK_METHOD: &str = "$/resultChunk";
const USAGE_STATE_METHODS: &[&str] = &[
    "capability.usage.state.begin",
    "capability.usage.state.readChunk",
    "capability.usage.state.stageChunk",
    "capability.usage.state.commit",
    "capability.usage.state.release",
];
const CORE_READ_METHODS: &[&str] = &[
    "capability.fs.read",
    "capability.fs.list",
    "capability.fs.stat",
    "capability.fs.readRange",
];
const PLANNER_EFFECTS: &[&str] = &["planner.install", "planner.uninstall"];
const PLANNER_COMMAND_METHODS: &[&str] = &[
    "capability.planner.run",
    "capability.process.outputChunk",
];
const PLANNER_PRIOR_METHOD: &str = "capability.planner.readPriorRange";
const WRITE_METHODS: &[&str] = &[
    "capability.fs.write",
    "capability.fs.mkdir",
    "capability.fs.remove",
];
const DETACHED_STOP_METHOD: &str = "capability.process.stopRun";
const DETACHED_INSPECT_METHOD: &str = "capability.process.inspectRun";
const REMOTE_STOP_METHOD: &str = "capability.hosts.stopOwned";
const ORCA_METHODS: &[&str] = &[
    "capability.orca.status",
    "capability.orca.liveAnswer",
    "capability.orca.prepare",
    "capability.orca.place",
    "capability.orca.terminal",
    "capability.orca.abandon",
    "capability.orca.start",
    "capability.orca.lookup",
    "capability.orca.adopt",
    "capability.orca.unstarted",
    "capability.orca.wait",
    "capability.orca.settle",
    "capability.orca.finish",
    "capability.orca.stop",
    "capability.orca.sessionState",
];

/// What the caller issues for one call (the `PluginCallOptions` subset on the wire).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CallIssue {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resources: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_home: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub planner_resources: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential_bindings: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expect_pid: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issuer: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttl_ms: Option<u64>,
}

pub struct OwnerCall {
    pub params: Value,
    pub host_methods: Vec<String>,
    pub caller_methods: Vec<String>,
}

pub(crate) fn call_authority(
    reg: &PluginRegistry,
    ctx: &Ctx,
    id: &str,
    method: &str,
    issue: &CallIssue,
) -> Result<Value, CoreError> {
    reg.with_entry(ctx, id, |entry, _cfg, grant| {
        if !enabled(entry.state) {
            return Err(plugin_unavailable(
                id,
                entry.state,
                entry.error.as_deref(),
            ));
        }
        let manifest = entry.manifest.as_ref().ok_or_else(|| {
            plugin_unavailable(id, entry.state, entry.error.as_deref())
        })?;
        let grants = grants_for(entry, grant);
        let mut sealed = seal_call_authority(ctx, manifest, &grants, entry, method, issue)?;
        let worktree_base = issue
            .resources
            .as_ref()
            .and_then(|r| r.get("worktree"))
            .and_then(|w| w.get("base"))
            .and_then(Value::as_str);
        contexts::attach_contexts(
            reg,
            ctx,
            id,
            entry,
            &grants,
            &mut sealed,
            worktree_base,
        )?;
        Ok(sealed)
    })
}

fn grants_for(entry: &InnerEntry, grant: Option<&pacer_plugin_host::PluginGrant>) -> Vec<String> {
    if entry.bundled {
        entry
            .manifest
            .as_ref()
            .and_then(|m| m.get("capabilities"))
            .and_then(Value::as_array)
            .map(|caps| {
                caps.iter()
                    .filter_map(|c| c.get("name").and_then(Value::as_str).map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default()
    } else {
        grant
            .map(|g| g.capabilities.clone())
            .unwrap_or_default()
    }
}

fn seal_call_authority(
    ctx: &Ctx,
    manifest: &Value,
    grants: &[String],
    entry: &InnerEntry,
    method: &str,
    issue: &CallIssue,
) -> Result<Value, CoreError> {
    let ttl_ms = issue
        .ttl_ms
        .filter(|ms| *ms > 0 && *ms <= 600_000)
        .unwrap_or(30_000);
    let sealed_resources = match issue.resources.as_ref() {
        Some(resources) => {
            provided::seal_provided(resources, grants, issue.account_home.as_deref())?
        }
        None => json!({
            "reads": [],
            "writes": [],
            "commands": [],
            "hosts": [],
        }),
    };
    let observation = observation_admission(method, grants, manifest).then(|| {
        let mut row = json!({
            "callToken": Uuid::new_v4().to_string(),
            "bootstrap": true,
            "readContext": {
                "home": ctx.home,
                "pacerHome": ctx.pacer_home,
                "now": ctx.now,
            },
        });
        if let Some(fp) = entry.observation_fingerprint.as_ref() {
            row["generation"] = Value::String(observation_generation(fp));
        }
        row
    });
    let mut out = json!({
        "resources": sealed_resources,
        "grants": grants,
        "ttlMs": ttl_ms,
        "owning": owning_call(manifest, method, grants, issue),
        "explicitWildcardGrant": !entry.bundled && grants.iter().any(|g| g == "net.http"),
    });
    if let Some(row) = observation {
        out["observation"] = row;
    }
    Ok(out)
}

fn observation_admission(method: &str, grants: &[String], manifest: &Value) -> bool {
    if !OBSERVATION_METHODS.contains(&method) {
        return false;
    }
    let declared = manifest_declares(manifest, "tasks.read")
        || manifest_declares(manifest, "events.subscribe");
    let granted = grants
        .iter()
        .any(|g| g == "tasks.read" || g == "events.subscribe");
    declared && granted
}

fn manifest_declares(manifest: &Value, name: &str) -> bool {
    manifest
        .get("capabilities")
        .and_then(Value::as_array)
        .is_some_and(|caps| {
            caps.iter()
                .any(|c| c.get("name").and_then(Value::as_str) == Some(name))
        })
}

fn owning_call(manifest: &Value, method: &str, grants: &[String], issue: &CallIssue) -> bool {
    observation_admission(method, grants, manifest)
        || method == "usage.read"
        || issue.planner_resources
        || issue.resources.is_some()
        || issue.credential_bindings.is_some()
        || manifest_declares(manifest, "hosts")
}

fn observation_generation(fingerprint: &str) -> String {
    format!("{:x}", Sha256::digest(fingerprint.as_bytes()))
}

pub(crate) fn owner_call(
    reg: &PluginRegistry,
    ctx: &Ctx,
    id: &str,
    method: &str,
    params: Value,
    deadline_ms: Option<u64>,
    issue: &CallIssue,
) -> Result<OwnerCall, CoreError> {
    let manifest = reg.with_entry(ctx, id, |entry, _, _| {
        entry
            .manifest
            .clone()
            .ok_or_else(|| plugin_unavailable(id, entry.state, entry.error.as_deref()))
    })?;
    let authority = call_authority(reg, ctx, id, method, issue)?;
    let spawn = spawn_spec(reg, ctx, id)?;
    let (host_methods, caller_methods) = split_methods(&manifest, method, issue, &authority)?;
    let process_env = process_env_for_commands(ctx, &authority);
    let mut params_out = json!({
        "id": id,
        "method": method,
        "params": params,
        "spawn": spawn,
        "authority": authority,
        "scopeRoots": {
            "home": ctx.home,
            "pacerHome": ctx.pacer_home,
            "accountHome": issue.account_home,
        },
    });
    if let Some(ms) = deadline_ms {
        params_out["deadlineMs"] = json!(ms);
    }
    if process_env.as_object().is_some_and(|m| !m.is_empty()) {
        params_out["processEnv"] = process_env;
    }
    if let Some(pid) = issue.expect_pid {
        params_out["expectPid"] = json!(pid);
    }
    Ok(OwnerCall {
        params: params_out,
        host_methods,
        caller_methods,
    })
}

fn process_env_for_commands(ctx: &Ctx, authority: &Value) -> Value {
    let commands = authority["resources"]["commands"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let mut merged = BTreeMap::new();
    for command in commands {
        if command.get("cwd").is_some()
            || command.get("env").is_some()
            || command.get("secretEnv").is_some()
        {
            continue;
        }
        let argv0 = command["argv"]
            .as_array()
            .and_then(|a| a.first())
            .and_then(Value::as_str)
            .unwrap_or_default();
        let name = std::path::Path::new(argv0)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(argv0);
        for (key, value) in minimal_environment(&ctx.env, name) {
            merged.insert(key, Value::String(value));
        }
    }
    serde_json::to_value(merged).unwrap_or(json!({}))
}

fn split_methods(
    manifest: &Value,
    method: &str,
    issue: &CallIssue,
    authority: &Value,
) -> Result<(Vec<String>, Vec<String>), CoreError> {
    let resources = issue.resources.as_ref();
    let writes = resources
        .and_then(|r| r.get("writes"))
        .and_then(Value::as_array)
        .is_some_and(|w| !w.is_empty());
    let stores = resources
        .and_then(|r| r.get("stores"))
        .and_then(Value::as_array)
        .is_some_and(|s| !s.is_empty());
    let log_reads = resources
        .and_then(|r| r.get("reads"))
        .and_then(Value::as_array)
        .is_some_and(|reads| {
            reads
                .iter()
                .any(|r| r.get("kind").and_then(Value::as_str) == Some("codex-logs"))
        });
    let effects = issue.planner_resources && PLANNER_EFFECTS.contains(&method);
    let chunked = method == "usage.read" || effects;
    let orca = resources
        .map(|r| r.get("orcaAttempt").is_some() || r.get("orcaLive").is_some())
        .unwrap_or(false);

    let mut host = Vec::new();
    if stores {
        host.extend(USAGE_STATE_METHODS.iter().copied().map(str::to_owned));
    }
    if issue.planner_resources || log_reads {
        host.extend(CORE_READ_METHODS.iter().copied().map(str::to_owned));
    }
    if chunked {
        host.push(RESULT_CHUNK_METHOD.into());
    }
    if writes {
        host.extend(WRITE_METHODS.iter().copied().map(str::to_owned));
    }
    if resources.is_some_and(|r| r.get("detachedStop").is_some()) {
        host.push(DETACHED_STOP_METHOD.into());
    }
    if resources.is_some_and(|r| r.get("detachedInspect").is_some()) {
        host.push(DETACHED_INSPECT_METHOD.into());
    }
    if resources.is_some_and(|r| r.get("remoteStop").is_some()) {
        host.push(REMOTE_STOP_METHOD.into());
    }
    if manifest_declares(manifest, "secrets.resolve") {
        host.push("capability.secrets.resolve".into());
    }
    host.push("capability.identity.sign".into());

    let mut caller = Vec::new();
    if issue.planner_resources {
        caller.extend(PLANNER_COMMAND_METHODS.iter().copied().map(str::to_owned));
        if effects {
            caller.push(PLANNER_PRIOR_METHOD.into());
        }
    }
    if method == "assistant.reply" && manifest_declares(manifest, "assistant.tool") {
        caller.push("capability.assistant.tool".into());
    }
    if orca {
        caller.extend(
            ORCA_METHODS
                .iter()
                .map(|name| (*name).to_owned()),
        );
    }
    let _ = authority;
    Ok((host, caller))
}