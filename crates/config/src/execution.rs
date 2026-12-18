//! The strategy's `execution:` section: full validation at load (FIX1) and the typed view (R5).
//!
//! TypeScript validated five keys at load and the rest lazily inside the drain
//! (`src/config/execution.ts`). Every key is checked once, at load, here.
use crate::yaml_value::Value;
use serde_json::Value as Json;

const KEYS: &[&str] = &[
    "auto_clean",
    "build_cache",
    "run_log_days",
    "run_log_max",
    "local_max_tasks",
    "local_memory_pressure_limit",
    "local_load_limit",
    "launch_mode",
    "session",
    "session_log_mb",
    "session_retention_days",
    "backend",
    "worktree",
    "base_branch",
    "registerRepos",
    "register_repos",
    "idle_after_min",
    "idle_fail_min",
    "transient_retry_min",
    "no_progress_min",
];
const IDLE_AFTER_MIN: f64 = 10.0;
const IDLE_FAIL_MIN: f64 = 30.0;

/// Every problem in the `execution:` section of `strategy` (the whole document), in a stable order:
/// the five checks TypeScript ran at load first, then the rest of `validateExecution`.
pub(crate) fn problems(strategy: &Value) -> Vec<String> {
    let mut out = Vec::new();
    let raw = match strategy.get("execution") {
        None | Some(Value::Null) => return out,
        Some(raw) if raw.is_object() => raw,
        Some(_) => return vec!["execution must be a mapping".into()],
    };
    if raw.get("auto_clean").is_some_and(|v| !v.is_boolean()) {
        out.push("execution.auto_clean must be a boolean".into());
    }
    if raw.get("local_max_tasks").is_some_and(|v| {
        !v.is_null() && v != "unlimited" && v.safe_integer().is_none_or(|n| n < 1.0)
    }) {
        out.push(
            "execution.local_max_tasks must be a whole number of at least 1, or \"unlimited\""
                .into(),
        );
    }
    if raw.get("local_memory_pressure_limit").is_some_and(|v| {
        !v.is_null() && !matches!(v.as_str(), Some("critical" | "warning" | "off"))
    }) {
        out.push("execution.local_memory_pressure_limit must be critical, warning or off".into());
    }
    if raw.get("local_load_limit").is_some_and(|v| {
        !v.is_null() && v != "off" && v.number().is_none_or(|n| !n.is_finite() || n <= 0.0)
    }) {
        out.push(
            "execution.local_load_limit must be a positive number (load per CPU core) or \"off\""
                .into(),
        );
    }
    if raw
        .get("launch_mode")
        .is_some_and(|v| v != "interactive" && v != "headless")
    {
        out.push("execution.launch_mode must be interactive or headless".into());
    }
    if let Some(map) = raw.as_object() {
        for key in map.keys().filter(|k| !KEYS.contains(&k.as_str())) {
            out.push(format!(
                "execution: unknown key \"{key}\" (allowed: {})",
                KEYS.join(", ")
            ));
        }
    }
    let set = |key: &str| raw.get(key).filter(|v| !v.is_null());
    let backend = set("backend").map_or("auto".into(), Value::string);
    if !["auto", "orca", "direct"].contains(&backend.as_str()) {
        out.push(format!(
            "execution.backend must be one of auto, orca, direct (got \"{backend}\")"
        ));
    }
    let base = set("base_branch");
    let worktree = set("worktree").map_or_else(
        || {
            if base.is_some() {
                "new-child"
            } else {
                "child-of-current"
            }
            .into()
        },
        Value::string,
    );
    if !["child-of-current", "new-child", "current"].contains(&worktree.as_str()) {
        out.push(format!(
            "execution.worktree must be one of child-of-current, new-child, current (got \"{worktree}\")"
        ));
    }
    if base.is_some_and(|v| {
        v.as_str().is_none_or(|s| {
            s.is_empty()
                || s.starts_with('-')
                || s.chars()
                    .any(|c| crate::settings::js_trim(&c.to_string()).is_empty())
        })
    }) {
        out.push("execution.base_branch must be a branch or ref name without spaces that does not start with \"-\"".into());
    }
    if raw.get("build_cache").is_some_and(|v| !v.is_boolean()) {
        out.push("execution.build_cache must be a boolean".into());
    }
    for (key, max) in [("run_log_days", 3650.0), ("run_log_max", 100_000.0)] {
        if raw.get(key).is_some_and(|v| {
            v.as_f64()
                .is_none_or(|n| n.fract() != 0.0 || !(0.0..=max).contains(&n))
        }) {
            out.push(format!(
                "execution.{key} must be an integer between 0 and {max}"
            ));
        }
    }
    if set("registerRepos")
        .or_else(|| raw.get("register_repos"))
        .is_some_and(|v| !v.is_boolean())
    {
        out.push("execution.registerRepos must be a boolean".into());
    }
    let mut minutes = |key: &str| {
        let v = set(key)?;
        let n = v
            .as_f64()
            .filter(|n| n.fract() == 0.0 && (1.0..=1440.0).contains(n));
        if n.is_none() {
            out.push(format!(
                "execution.{key} must be a whole number of minutes between 1 and 1440"
            ));
        }
        n
    };
    let after = minutes("idle_after_min");
    let fail = minutes("idle_fail_min");
    minutes("transient_retry_min");
    let no_progress = minutes("no_progress_min");
    if fail.unwrap_or(IDLE_FAIL_MIN) <= after.unwrap_or(IDLE_AFTER_MIN) {
        out.push("execution.idle_fail_min must be greater than execution.idle_after_min".into());
    }
    // Only an explicit no_progress_min is compared, so a long idle_after_min stays valid.
    if no_progress.is_some_and(|n| n <= after.unwrap_or(IDLE_AFTER_MIN)) {
        out.push("execution.no_progress_min must be greater than execution.idle_after_min".into());
    }
    if raw
        .get("session")
        .is_some_and(|v| v != "pty" && v != "pipe")
    {
        out.push("execution.session must be pipe or pty".into());
    }
    for (key, max) in [
        ("session_log_mb", 256.0),
        ("session_retention_days", 3650.0),
    ] {
        if raw.get(key).is_some_and(|v| {
            v.as_f64()
                .is_none_or(|n| n.fract() != 0.0 || n < 1.0 || n > max)
        }) {
            out.push(format!(
                "execution.{key} must be an integer between 1 and {max}"
            ));
        }
    }
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemoryPressureLimit {
    Critical,
    Warning,
    Off,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LaunchMode {
    Interactive,
    Headless,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Backend {
    Auto,
    Orca,
    Direct,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Worktree {
    ChildOfCurrent,
    NewChild,
    Current,
}

/// Local tasks that run at once when `execution.local_max_tasks` is unset.
pub const DEFAULT_LOCAL_MAX_TASKS: u64 = 3;
/// Days a settled task keeps its run logs when `execution.run_log_days` is unset.
pub const DEFAULT_RUN_LOG_DAYS: u64 = 7;
/// Settled tasks whose run logs are kept when `execution.run_log_max` is unset.
pub const DEFAULT_RUN_LOG_MAX: u64 = 200;

/// The validated `execution:` section with its defaults (R5). Durations are seconds.
#[derive(Debug, Clone, PartialEq)]
pub struct Execution {
    pub auto_clean: bool,
    /// Unset is [`DEFAULT_LOCAL_MAX_TASKS`]; `None` is no fixed cap (`"unlimited"`).
    pub local_max_tasks: Option<u64>,
    /// `execution.build_cache`: share compiled Rust dependencies across tasks through sccache. On unless false.
    pub build_cache: bool,
    /// Settled tasks' run logs are pruned after this many days; 0 keeps them by age.
    pub run_log_days: u64,
    /// At most this many settled tasks keep their run logs; 0 means no count limit.
    pub run_log_max: u64,
    pub local_memory_pressure_limit: MemoryPressureLimit,
    /// Load per CPU core; `None` is off.
    pub local_load_limit: Option<f64>,
    pub launch_mode: LaunchMode,
    pub backend: Backend,
    pub worktree: Worktree,
    pub base_branch: Option<String>,
    pub register_repos: Option<bool>,
    pub idle_after_s: u64,
    pub idle_fail_s: u64,
    pub transient_retry_s: u64,
    pub no_progress_s: u64,
    pub session_pty: Option<bool>,
    pub session_log_mb: Option<u64>,
    pub session_retention_days: Option<u64>,
}

impl Execution {
    /// Reads an `execution` object that [`problems`] accepted; anything absent takes its default.
    pub(crate) fn from_validated(raw: &Json) -> Self {
        let text = |key: &str| raw.get(key).and_then(Json::as_str);
        let whole = |key: &str| raw.get(key).and_then(Json::as_f64).map(|n| n as u64);
        let minutes =
            |key: &str, default: f64| whole(key).map_or(default, |n| n as f64) as u64 * 60;
        let base_branch = text("base_branch").map(str::to_owned);
        let idle_after_s = minutes("idle_after_min", IDLE_AFTER_MIN);
        Self {
            auto_clean: raw
                .get("auto_clean")
                .and_then(Json::as_bool)
                .unwrap_or(true),
            local_max_tasks: match raw.get("local_max_tasks") {
                Some(Json::String(s)) if s == "unlimited" => None,
                Some(Json::Null) | None => Some(DEFAULT_LOCAL_MAX_TASKS),
                Some(v) => v.as_f64().map(|n| n as u64),
            },
            build_cache: raw
                .get("build_cache")
                .and_then(Json::as_bool)
                .unwrap_or(true),
            run_log_days: whole("run_log_days").unwrap_or(DEFAULT_RUN_LOG_DAYS),
            run_log_max: whole("run_log_max").unwrap_or(DEFAULT_RUN_LOG_MAX),
            local_memory_pressure_limit: match text("local_memory_pressure_limit") {
                Some("warning") => MemoryPressureLimit::Warning,
                Some("off") => MemoryPressureLimit::Off,
                _ => MemoryPressureLimit::Critical,
            },
            local_load_limit: raw.get("local_load_limit").and_then(Json::as_f64),
            launch_mode: if text("launch_mode") == Some("headless") {
                LaunchMode::Headless
            } else {
                LaunchMode::Interactive
            },
            backend: match text("backend") {
                Some("orca") => Backend::Orca,
                Some("direct") => Backend::Direct,
                _ => Backend::Auto,
            },
            worktree: match (text("worktree"), base_branch.is_some()) {
                (Some("current"), _) => Worktree::Current,
                (Some("new-child"), _) | (None, true) => Worktree::NewChild,
                _ => Worktree::ChildOfCurrent,
            },
            base_branch,
            register_repos: raw
                .get("registerRepos")
                .or_else(|| raw.get("register_repos"))
                .and_then(Json::as_bool),
            idle_after_s,
            idle_fail_s: minutes("idle_fail_min", IDLE_FAIL_MIN),
            transient_retry_s: minutes("transient_retry_min", 10.0),
            // Unset, the no-progress window stays a minute past `idle_after_min` (R5).
            no_progress_s: whole("no_progress_min")
                .map_or((idle_after_s + 60).max(1800), |n| n * 60),
            session_pty: text("session").map(|s| s == "pty"),
            session_log_mb: whole("session_log_mb"),
            session_retention_days: whole("session_retention_days"),
        }
    }
}

/// `buildCacheConfigured`: `execution.build_cache` from the active strategy. A missing or unreadable
/// strategy keeps the default (on).
pub fn build_cache_configured(home: &std::path::Path) -> bool {
    crate::strategy::load_strategy(home)
        .map(|strategy| strategy.pointer("/execution/build_cache") != Some(&Json::Bool(false)))
        .unwrap_or(true)
}

/// `runLogLimits`: `(run_log_days, run_log_max)` from the active strategy, or the defaults when it
/// is missing or unreadable.
pub fn run_log_limits(home: &std::path::Path) -> (u64, u64) {
    let strategy = crate::strategy::load_strategy(home).unwrap_or(Json::Null);
    let limit = |key: &str, default: u64| {
        strategy
            .pointer(&format!("/execution/{key}"))
            .and_then(Json::as_f64)
            .map_or(default, |n| n as u64)
    };
    (
        limit("run_log_days", DEFAULT_RUN_LOG_DAYS),
        limit("run_log_max", DEFAULT_RUN_LOG_MAX),
    )
}
