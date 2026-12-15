//! The native `snapshot.get` (S1.15): one place composes the probes the read model reads, for the
//! `snapshot.get` op on both doors, `GET /v3/snapshot` and the pump's entity events, so they
//! agree. The S1 sections (status, tasks, attention, capacity, activity, runs) are real. Of the
//! parts other slices own, the ones an owner crate can already read are real too: policy (from
//! the status), machine, the service identity, desktop updates and agent sessions. A part with no
//! native source yet keeps the read model's neutral value and is named in `snapshot.degraded`
//! (additive, API-1), so a client never mistakes it for a real answer (R6).
#![allow(clippy::result_large_err)]
use pacer_foundation::{Ctx, api::CoreError};
use pacer_read_model::{ActiveSession, Probes, SessionProbe, StatusInput, js::number};
use pacer_routing::machine::{Limits, Pressure, machine_guard, system_signals};
use pacer_status::cache::StatusCache;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex, OnceLock};

/// Parts without a native source yet: `(section, slice that owns the source)`.
const DEGRADED: &[(&str, &str)] = &[
    // The setup checklist reads the service manager, which a snapshot read must not touch.
    ("setup", "S4"),
    // Whether the service is installed (service manager) and the path-probe `waiting` field.
    ("service", "S4"),
    // `service.notifiers` and `service.notifier` come from the client registry.
    ("service", "S5"),
    // The discovery pairing item needs the discovery rule input.
    ("attention", "S5"),
];

static CACHE: Mutex<Option<Arc<StatusCache>>> = Mutex::new(None);

/// The service's status cache, which every snapshot of this process reads its status from.
pub fn register_status_cache(cache: &Arc<StatusCache>) {
    *CACHE.lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::clone(cache));
}

fn degraded() -> Vec<Value> {
    DEGRADED
        .iter()
        .map(|(section, slice)| json!({"section": section, "slice": slice}))
        .collect()
}

/// `sw_vers -productVersion`, abandoned after a second (as the TypeScript owner does).
fn macos_version() -> Option<String> {
    let mut child = std::process::Command::new("/usr/bin/sw_vers")
        .arg("-productVersion")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .ok()?;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => break,
            Ok(None) if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
            Ok(Some(_)) | Err(_) => return None,
        }
    }
    let mut text = String::new();
    std::io::Read::read_to_string(&mut child.stdout.take()?, &mut text).ok()?;
    Some(text.trim().to_owned())
}

fn machine_os() -> &'static str {
    static OS: OnceLock<String> = OnceLock::new();
    OS.get_or_init(|| match std::env::consts::OS {
        "macos" => macos_version().map_or_else(
            || "macOS (version unavailable)".to_owned(),
            |version| format!("macOS {version}"),
        ),
        "windows" => "win32".to_owned(),
        other => other.to_owned(),
    })
}

/// Node's `os.arch()` name for the Rust target architecture.
fn node_arch() -> &'static str {
    match std::env::consts::ARCH {
        "aarch64" => "arm64",
        "x86_64" => "x64",
        "x86" => "ia32",
        "powerpc64" => "ppc64",
        "loongarch64" => "loong64",
        other => other,
    }
}

/// `machineGuardState`: the host's signals against the strategy's local limits.
fn machine(strategy: &Value) -> Value {
    let (limits, signals) = (Limits::from_strategy(strategy), system_signals());
    let limit = limits.pressure.map_or("off", Pressure::name);
    let mut out = json!({
        "os": machine_os(),
        "arch": node_arch(),
        "memoryPressure": signals.memory_pressure.map(Pressure::name),
        "memoryPressureLimit": limit,
        "loadPerCore": signals.load_per_core.map(number),
        "loadLimit": limits.load.map(number),
    });
    match machine_guard(&limits, &signals) {
        Some(guard) => {
            out["open"] = json!(false);
            out["reason"] = json!(guard.code());
            out["detail"] = json!(guard.detail);
        }
        None => {
            out["open"] = json!(true);
            if signals.memory_pressure.is_none() && limit != "off" {
                out["detail"] = json!("memory pressure signal unavailable");
            }
        }
    }
    out
}

fn service(ctx: &Ctx) -> Value {
    static STARTED_AT: OnceLock<u64> = OnceLock::new();
    let started = STARTED_AT.get_or_init(|| ctx.now as u64);
    let mut out = json!({});
    if let Err(error) = pacer_lifecycle::read_project_strategies(&ctx.pacer_home) {
        out["projectStrategyError"] = json!(error.to_string());
    }
    out["version"] = json!(pacer_setup::facts::version());
    out["protocol"] = json!(super::meta_ops::PROTOCOL_VERSION);
    out["pid"] = json!(std::process::id());
    out["startedAt"] = json!(started);
    out
}

/// The read model's probes over `status`, and the parts that stay degraded.
pub fn probes(ctx: &Ctx, status: &Value) -> (Probes, Vec<Value>) {
    let strategy = pacer_read_model::fallback_strategy(&ctx.pacer_home);
    let sessions = pacer_sessions::agents::active_agent_sessions(ctx)
        .into_iter()
        .map(|s| ActiveSession {
            task_id: s.task_id,
            executor: s.executor,
        })
        .collect();
    // The status carries the policy when it was just computed; a cached or failed status does not,
    // and `snapshot.get` always answers it (the TypeScript owner reads it on every call).
    let policy = match &status["policy"] {
        Value::Null => pacer_status::policy::policy_summary(ctx, &[]).unwrap_or(Value::Null),
        given => given.clone(),
    };
    let probes = Probes {
        setup: json!({"open": 0, "items": []}),
        policy,
        machine: machine(&strategy),
        service: service(ctx),
        desktop_updates: pacer_desktop_update::ops::runtime(&ctx.pacer_home)
            .map(|runtime| runtime.list_statuses())
            .unwrap_or_default(),
        service_installed: false,
        can_pair: false,
        sessions: SessionProbe {
            revision: pacer_sessions::agents::agent_sessions_revision(ctx),
            active: sessions,
        },
    };
    let mut degraded = degraded();
    if probes.policy.is_null() {
        degraded.push(json!({"section": "policy", "slice": "S4"}));
    }
    (probes, degraded)
}

/// The status the snapshot is read from: the service's status cache when one is running, else the
/// read model's own fresh value or a read-only compute (a stdio door has no cache).
async fn status_input(ctx: &Ctx, scoped: bool) -> StatusInput {
    let cache = CACHE.lock().unwrap_or_else(|e| e.into_inner()).clone();
    if let Some(cache) = cache {
        return match cache.get().await {
            Ok(status) => StatusInput::Provided(status),
            Err(error) => StatusInput::Failure(error.message),
        };
    }
    let fresh = pacer_task_ops::snapshot_get_ops::model()
        .lock()
        .is_ok_and(|m| m.status_cache_fresh(ctx, pacer_read_model::STATUS_CACHE_MAX_AGE_S));
    if fresh && !scoped {
        return StatusInput::Cached;
    }
    let runtime =
        super::usage_jobs::status().unwrap_or_else(|_| pacer_setup::facts::runtime().clone());
    let strategy = pacer_read_model::fallback_strategy(&ctx.pacer_home);
    let opts = pacer_status::compute::StatusOptions {
        read_only: true,
        ..Default::default()
    };
    match pacer_status::compute::compute_status(ctx, &strategy, &opts, &runtime).await {
        Ok(status) => StatusInput::Provided(status),
        Err(error) => StatusInput::Failure(error.message),
    }
}

/// `snapshot.get`: the v3 wire `{protocol, seq, snapshot}`, with `snapshot.degraded`.
pub async fn snapshot_wire(ctx: &Ctx, params: Value) -> Result<Value, CoreError> {
    let repo = pacer_task_ops::status_ops::repo_param(&params)?;
    let status = status_input(ctx, repo.is_some()).await;
    let value = match &status {
        StatusInput::Provided(status) => status.clone(),
        _ => Value::Null,
    };
    let (probes, degraded) = probes(ctx, &value);
    let alive = |pid: i64| pid > 0 && pacer_events::task_data::pid_alive(pid);
    let mut wire = pacer_task_ops::snapshot_get_ops::compose(ctx, repo, &probes, status, &alive)?;
    wire["snapshot"]["degraded"] = Value::Array(degraded);
    Ok(wire)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    fn home(strategy: &str) -> (tempfile::TempDir, Ctx) {
        let dir = tempfile::tempdir().unwrap();
        let pacer = dir.path().join(".pacer");
        std::fs::create_dir_all(&pacer).unwrap();
        std::fs::write(pacer.join("strategy.yaml"), strategy).unwrap();
        let ctx = Ctx::with(
            dir.path().into(),
            pacer,
            Default::default(),
            1_800_000_000.0,
        );
        (dir, ctx)
    }

    /// The machine, service and policy parts keep the TypeScript owner's key order and stable
    /// values (`test/fixtures/snapshot-native/capture.ts`); host-volatile values are masked on
    /// both sides. The notifiers are the one part this build cannot read yet (`degraded`).
    #[test]
    fn the_probe_parts_match_the_typescript_owner_byte_for_byte() {
        let golden: Value = serde_json::from_str(include_str!(
            "../../../../test/fixtures/snapshot-native/ts-parts.json"
        ))
        .unwrap();
        let (_dir, ctx) = home(golden["strategy"].as_str().unwrap());
        let policy = pacer_status::policy::policy_summary(&ctx, &[]).unwrap();
        let (probes, degraded) = probes(&ctx, &json!({"policy": policy}));
        let mut machine = probes.machine.clone();
        for (key, mask) in [
            ("os", "<os>"),
            ("arch", "<arch>"),
            ("memoryPressure", "<pressure>"),
            ("loadPerCore", "<load>"),
        ] {
            machine[key] = json!(mask);
        }
        let mut service = probes.service.clone();
        service["version"] = json!("<version>");
        service["pid"] = json!(0);
        service["startedAt"] = json!(0);
        let mut expected = golden["service"].clone();
        let map = expected.as_object_mut().unwrap();
        map.shift_remove("notifiers");
        map.shift_remove("notifier");
        let text = |value: &Value| serde_json::to_string(value).unwrap();
        assert_eq!(text(&machine), text(&golden["machine"]));
        assert_eq!(text(&service), text(&expected));
        assert_eq!(text(&probes.policy), text(&golden["policy"]));
        assert_eq!(
            text(&json!(probes.desktop_updates)),
            text(&golden["desktopUpdates"])
        );
        // The notifiers are listed, never silently empty (R6).
        assert!(degraded.contains(&json!({"section": "service", "slice": "S5"})));
    }

    /// A cached or failed status carries no policy; the snapshot still answers the real one.
    #[test]
    fn a_status_without_a_policy_still_answers_the_policy_and_lists_the_rest() {
        let (_dir, ctx) = home("");
        let (probes, degraded) = probes(&ctx, &Value::Null);
        assert!(probes.policy.is_object(), "{}", probes.policy);
        let sections: Vec<_> = degraded
            .iter()
            .map(|d| d["section"].as_str().unwrap())
            .collect();
        assert_eq!(sections, ["setup", "service", "service", "attention"]);
        assert!(degraded.iter().all(|d| d["slice"].is_string()));
    }

    #[test]
    fn node_arch_names_follow_process_arch() {
        assert!(["arm64", "x64", "ia32"].contains(&node_arch()) || cfg!(not(target_arch = "x86")));
        assert_eq!(node_arch() == "x64", cfg!(target_arch = "x86_64"));
    }
}
