//! Additional execution validation performed by config's effective-value read.
use crate::settings::SettingsError;
use crate::yaml_value::Value;

pub(crate) fn validate(raw: &Value) -> Result<(), SettingsError> {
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
    let mut problems = Vec::new();
    if let Some(map) = raw.as_object() {
        for key in map.keys().filter(|k| !KEYS.contains(&k.as_str())) {
            problems.push(format!(
                "execution: unknown key \"{key}\" (allowed: {})",
                KEYS.join(", ")
            ));
        }
    }
    let backend = raw
        .get("backend")
        .filter(|v| !v.is_null())
        .map(Value::string)
        .unwrap_or("auto".into());
    if !["auto", "orca", "direct"].contains(&backend.as_str()) {
        problems.push(format!(
            "execution.backend must be one of auto, orca, direct (got \"{backend}\")"
        ));
    }
    let base = raw.get("base_branch").filter(|v| !v.is_null());
    let worktree = raw
        .get("worktree")
        .filter(|v| !v.is_null())
        .map(Value::string)
        .unwrap_or(
            if base.is_some() {
                "new-child"
            } else {
                "child-of-current"
            }
            .into(),
        );
    if !["child-of-current", "new-child", "current"].contains(&worktree.as_str()) {
        problems.push(format!("execution.worktree must be one of child-of-current, new-child, current (got \"{worktree}\")"));
    }
    if base.is_some_and(|v| {
        v.as_str().is_none_or(|s| {
            s.is_empty()
                || s.starts_with('-')
                || s.chars()
                    .any(|c| super::settings::js_trim(&c.to_string()).is_empty())
        })
    }) {
        problems.push("execution.base_branch must be a branch or ref name without spaces that does not start with \"-\"".into());
    }
    if raw.get("build_cache").is_some_and(|v| !v.is_boolean()) {
        problems.push("execution.build_cache must be a boolean".into());
    }
    for (key, max) in [("run_log_days", 3650.), ("run_log_max", 100000.)] {
        if raw.get(key).is_some_and(|v| {
            v.as_f64()
                .is_none_or(|n| n.fract() != 0. || n < 0. || n > max)
        }) {
            problems.push(format!(
                "execution.{key} must be an integer between 0 and {max}"
            ));
        }
    }
    if raw
        .get("registerRepos")
        .filter(|v| !v.is_null())
        .or_else(|| raw.get("register_repos"))
        .is_some_and(|v| !v.is_boolean())
    {
        problems.push("execution.registerRepos must be a boolean".into());
    }
    let mut mins = |key: &str, default: f64| {
        let Some(v) = raw.get(key).filter(|v| !v.is_null()) else {
            return default;
        };
        if let Some(n) = v
            .as_f64()
            .filter(|n| n.fract() == 0. && (1. ..=1440.).contains(n))
        {
            n
        } else {
            problems.push(format!(
                "execution.{key} must be a whole number of minutes between 1 and 1440"
            ));
            default
        }
    };
    let after = mins("idle_after_min", 10.);
    let fail = mins("idle_fail_min", 30.);
    mins("transient_retry_min", 10.);
    // NaN marks an unset or invalid value, which (as in TypeScript) skips the comparison below.
    let no_progress = mins("no_progress_min", f64::NAN);
    if fail <= after {
        problems
            .push("execution.idle_fail_min must be greater than execution.idle_after_min".into());
    }
    // Only an explicit no_progress_min is compared, so an existing long idle_after_min stays valid.
    if no_progress <= after {
        problems
            .push("execution.no_progress_min must be greater than execution.idle_after_min".into());
    }
    if raw
        .get("session")
        .is_some_and(|v| v != "pty" && v != "pipe")
    {
        problems.push("execution.session must be pipe or pty".into());
    }
    for (key, max) in [("session_log_mb", 256.), ("session_retention_days", 3650.)] {
        if raw.get(key).is_some_and(|v| {
            v.as_f64()
                .is_none_or(|n| n.fract() != 0. || n < 1. || n > max)
        }) {
            problems.push(format!(
                "execution.{key} must be an integer between 1 and {max}"
            ));
        }
    }
    if problems.is_empty() {
        Ok(())
    } else {
        Err(SettingsError::invalid(format!(
            "invalid execution section in the strategy:\n{}",
            problems
                .iter()
                .map(|p| format!("  - {p}"))
                .collect::<Vec<_>>()
                .join("\n")
        )))
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::validate;

    fn check(yaml: &str) -> Result<(), String> {
        validate(&crate::doc::parse_yaml_value(yaml).unwrap()).map_err(|e| e.message)
    }

    #[test]
    fn disk_release_keys_match_typescript_validation() {
        assert_eq!(
            check("build_cache: false\nrun_log_days: 0\nrun_log_max: 200\n"),
            Ok(())
        );
        assert!(
            check("build_cache: yes\n")
                .unwrap_err()
                .contains("execution.build_cache must be a boolean")
        );
        for (key, bad) in [
            ("run_log_days", "-1"),
            ("run_log_days", "3651"),
            ("run_log_max", "1.5"),
        ] {
            let message = check(&format!("{key}: {bad}\n")).unwrap_err();
            assert!(
                message.contains(&format!("execution.{key} must be an integer between 0 and")),
                "{key}={bad}: {message}"
            );
        }
    }

    #[test]
    fn transient_retry_min_accepts_positive_whole_minutes() {
        assert_eq!(check("transient_retry_min: 5\n"), Ok(()));
        assert_eq!(check("idle_after_min: 10\n"), Ok(()));
        for bad in ["0", "-1", "2.5", "\"10\""] {
            let message = check(&format!("transient_retry_min: {bad}\n")).unwrap_err();
            assert!(
                message.contains("execution.transient_retry_min must be a whole number of minutes between 1 and 1440"),
                "{bad}: {message}"
            );
        }
    }

    #[test]
    fn no_progress_min_must_exceed_idle_after_min() {
        assert_eq!(check("no_progress_min: 45\n"), Ok(()));
        assert_eq!(check("idle_after_min: 40\nidle_fail_min: 50\n"), Ok(()));
        for bad in ["0", "2.5", "\"30\""] {
            let message = check(&format!("no_progress_min: {bad}\n")).unwrap_err();
            assert!(
                message.contains(
                    "execution.no_progress_min must be a whole number of minutes between 1 and 1440"
                ),
                "{bad}: {message}"
            );
        }
        for yaml in [
            "no_progress_min: 10\n",
            "idle_after_min: 20\nidle_fail_min: 50\nno_progress_min: 20\n",
        ] {
            let message = check(yaml).unwrap_err();
            assert!(
                message.contains(
                    "execution.no_progress_min must be greater than execution.idle_after_min"
                ),
                "{yaml}: {message}"
            );
        }
    }
}
