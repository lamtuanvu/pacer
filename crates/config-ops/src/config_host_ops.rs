//! The host-dependent `config.get` fields, sampled natively (`src/api/config-host-bridge.ts`,
//! `src/core/config.ts`): which terminals are installed, what the machine guard sees now, and
//! the planners this strategy can run.
use pacer_config::{
    Strategy,
    execution::{Execution, MemoryPressureLimit},
    settings::{
        ExecutionGuardLimits, MachineSignals, TerminalPlatform, compose_host_fields,
        host_fields_from_parts,
    },
};
use pacer_foundation::Ctx;
use pacer_store::{TaskFilter, TaskStore};
use serde_json::Value;
use std::{
    path::{Path, PathBuf},
    process::Command,
};

/// The planner agents and the account kind each runs on (`PLANNERS`, `ACCOUNT_KIND`).
const PLANNERS: [(&str, &str); 4] = [
    ("claude-code", "claude"),
    ("codex", "codex"),
    ("cursor", "cursor"),
    ("opencode", "endpoint"),
];
const DARWIN_APPS: [(&str, &str); 3] = [
    ("ghostty", "Ghostty"),
    ("iterm", "iTerm"),
    ("terminal-app", "Terminal"),
];
const OTHER_TERMINALS: [&str; 6] = [
    "ghostty",
    "wezterm",
    "kitty",
    "alacritty",
    "gnome-terminal",
    "x-terminal-emulator",
];

/// `Bun.which`: the first executable regular file named `name` in a `PATH` directory.
fn which(name: &str, path: &str) -> bool {
    use std::os::unix::fs::PermissionsExt;
    path.split(':').filter(|dir| !dir.is_empty()).any(|dir| {
        std::fs::metadata(Path::new(dir).join(name))
            .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
    })
}

fn detected_terminals(ctx: &Ctx) -> Vec<&'static str> {
    if cfg!(target_os = "macos") {
        let roots = [
            PathBuf::from("/Applications"),
            ctx.home.join("Applications"),
            PathBuf::from("/System/Applications/Utilities"),
        ];
        DARWIN_APPS
            .iter()
            .filter(|(_, app)| roots.iter().any(|r| r.join(format!("{app}.app")).exists()))
            .map(|(value, _)| *value)
            .collect()
    } else {
        let path = ctx
            .env
            .get("PATH")
            .cloned()
            .or_else(|| std::env::var("PATH").ok())
            .unwrap_or_default();
        OTHER_TERMINALS
            .iter()
            .filter(|bin| which(bin, &path))
            .copied()
            .collect()
    }
}

/// `machineSignals`: macOS memory pressure and the one-minute load per core. A signal the host
/// cannot read stays `None`, which keeps the guard open.
fn machine_signals() -> MachineSignals {
    let sysctl = |name: &str| {
        let out = Command::new("/usr/sbin/sysctl")
            .args(["-n", name])
            .output()
            .ok()?;
        out.status
            .success()
            .then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned())
    };
    let memory_pressure = if cfg!(target_os = "macos") {
        sysctl("kern.memorystatus_vm_pressure_level")
            .and_then(|level| level.parse::<u32>().ok())
            .and_then(|level| match level {
                1 => Some("normal"),
                2 => Some("warning"),
                4 => Some("critical"),
                _ => None,
            })
            .map(str::to_owned)
    } else {
        None
    };
    let average = if cfg!(target_os = "macos") {
        // `{ 1.52 1.60 1.71 }`
        sysctl("vm.loadavg").and_then(|text| {
            text.trim_matches(['{', '}', ' '])
                .split_whitespace()
                .next()?
                .parse::<f64>()
                .ok()
        })
    } else {
        std::fs::read_to_string("/proc/loadavg")
            .ok()
            .and_then(|text| text.split_whitespace().next()?.parse::<f64>().ok())
    };
    let cores = std::thread::available_parallelism().map_or(0, |n| n.get());
    let load_per_core = average
        .filter(|avg| avg.is_finite() && cores > 0)
        .map(|avg| (avg / cores as f64 * 100.0).round() / 100.0);
    MachineSignals {
        memory_pressure,
        load_per_core,
    }
}

fn limits(execution: &Execution) -> ExecutionGuardLimits {
    ExecutionGuardLimits {
        memory_pressure_limit: match execution.local_memory_pressure_limit {
            MemoryPressureLimit::Critical => "critical",
            MemoryPressureLimit::Warning => "warning",
            MemoryPressureLimit::Off => "off",
        }
        .into(),
        load_limit: execution.local_load_limit,
    }
}

/// `slotUse(running tasks).local`.
fn used_local_slots(ctx: &Ctx) -> u64 {
    let Ok(mut store) = TaskStore::open(&ctx.pacer_home) else {
        return 0;
    };
    let filter = TaskFilter {
        states: Some(&["running"]),
        ..TaskFilter::default()
    };
    let tasks = store.list(&filter).unwrap_or_default();
    pacer_lifecycle::slot_use(&tasks)["local"]
        .as_u64()
        .unwrap_or(0)
}

/// Runner ids of the accounts each planner agent can run on. The account an agent has alone,
/// without a home or Orca account, is its default and goes unspelled.
fn planners(ctx: &Ctx, strategy: &Strategy) -> Vec<String> {
    let accounts = strategy.value()["accounts"].as_object();
    let on = |kind: &str| -> Vec<(&String, &Value)> {
        accounts
            .into_iter()
            .flatten()
            .filter(|(_, a)| a["kind"] == kind)
            .collect()
    };
    PLANNERS
        .iter()
        .flat_map(|(agent, kind)| {
            let candidates = on(kind);
            let defaults: Vec<&&String> = candidates
                .iter()
                .filter(|(_, a)| a["home"].is_null() && a["orcaAccount"].is_null())
                .map(|(name, _)| name)
                .collect();
            let default = (*agent != "opencode" && defaults.len() == 1).then(|| defaults[0]);
            candidates
                .iter()
                .filter(|(_, a)| {
                    a["source"] != "orca" || pacer_account_ops::account_folder(ctx, a).is_some()
                })
                .map(|(name, _)| {
                    if default.is_some_and(|d| d == name) {
                        (*agent).to_owned()
                    } else {
                        format!("{agent}#{name}")
                    }
                })
                .collect::<Vec<_>>()
        })
        .collect()
}

/// `terminalChoices`, `machine` and `planners` for `config.get`. A strategy that does not load
/// has no planners and the default guard limits; `config.get` reports that failure itself.
pub fn host_parts(ctx: &Ctx) -> Value {
    let strategy = Strategy::load(&ctx.pacer_home).ok();
    let platform = if cfg!(target_os = "macos") {
        TerminalPlatform::Darwin
    } else {
        TerminalPlatform::Other
    };
    let guard = strategy
        .as_ref()
        .map(|s| limits(&s.execution))
        .unwrap_or_default();
    let planners = strategy
        .as_ref()
        .map_or_else(Vec::new, |s| planners(ctx, s));
    let fields = host_fields_from_parts(
        platform,
        &detected_terminals(ctx),
        used_local_slots(ctx),
        &machine_signals(),
        &guard,
        &planners,
    );
    compose_host_fields(&fields)
}
