#![allow(clippy::unwrap_used)]
use pacer_config::settings::{
    CONFIG_KEYS, PLANNER_INSTALL_UNAVAILABLE, SetOptions, get_settings, set_setting,
};
use serde_json::{Value, json};
use std::fs;

// Workspace builds unify serde_json's arbitrary_precision feature, which compares numbers by spelling.
fn canonical_numbers(value: Value) -> Value {
    match value {
        Value::Number(n) if n.as_i64().is_none() && n.as_u64().is_none() => {
            n.as_f64().map_or(Value::Number(n), |f| json!(f))
        }
        Value::Array(items) => Value::Array(items.into_iter().map(canonical_numbers).collect()),
        Value::Object(map) => Value::Object(
            map.into_iter()
                .map(|(k, v)| (k, canonical_numbers(v)))
                .collect(),
        ),
        other => other,
    }
}

#[test]
fn all_pure_settings_match_typescript_results_errors_and_edits() {
    let cases: Value = serde_json::from_str(include_str!("fixtures/settings.json")).unwrap();
    let mut exercised = std::collections::HashSet::new();
    let mut failures = Vec::new();
    let update = std::env::var_os("PACER_UPDATE_GOLDEN").is_some();
    let mut updated = cases.clone();
    for (index, c) in cases["cases"].as_array().unwrap().iter().enumerate() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("strategy.yaml");
        let before = c.get("before").unwrap_or(&cases["base"]).as_str().unwrap();
        fs::write(&path, before).unwrap();
        let key = c["key"].as_str().unwrap();
        exercised.insert(key.to_owned());
        let options = SetOptions {
            terminal_presets_only: c["presetsOnly"] == true,
            integrations: c["integrations"].as_str(),
            executor_session: c["env"]["PACER_ROLE"] == "executor",
            backend_env: c["env"]["PACER_BACKEND"].as_str(),
        };
        let mut actual = match set_setting(&path, "default", key, &c["input"], options) {
            Ok(result) => json!({"result":result}),
            Err(e) => {
                let mut err = json!({"code":e.code,"message":e.message});
                if let Some(hint) = e.hint {
                    err["hint"] = json!(hint);
                }
                json!({"error":err})
            }
        };
        let after = fs::read_to_string(&path).unwrap();
        if after != before {
            actual["after"] = json!(after);
        }
        match get_settings(&path, "default", options.backend_env, &json!({})) {
            Ok(result) => actual["keys"] = result["keys"].clone(),
            Err(e) => actual["getError"] = json!({"code":e.code,"message":e.message}),
        }
        let normalize = |v: Value| -> Value {
            serde_json::from_str(
                &serde_json::to_string(&v)
                    .unwrap()
                    .replace(path.to_str().unwrap(), "strategy.yaml"),
            )
            .unwrap()
        };
        let actual = canonical_numbers(normalize(actual));
        let mut expected = c["expected"].clone();
        if let Some(index) = expected.get("keys").and_then(Value::as_u64) {
            expected["keys"] = cases["views"][index as usize].clone();
        }
        if update {
            updated["cases"][index]["expected"] = actual.clone();
        }
        let expected = canonical_numbers(expected);
        if actual != expected {
            failures.push(format!(
                "{}\nactual: {actual}\nexpected: {}",
                c["name"], expected
            ));
        }
    }
    if update {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/settings.json");
        fs::write(path, serde_json::to_string_pretty(&updated).unwrap()).unwrap();
        return;
    }
    for key in CONFIG_KEYS {
        assert!(exercised.contains(*key), "missing {key}");
    }
    assert!(
        failures.is_empty(),
        "{} cases failed:\n{}",
        failures.len(),
        failures.join("\n")
    );
}

#[test]
fn read_dependencies_and_backend_override_are_explicit() {
    use pacer_config::settings::{
        ExecutionGuardLimits, MachineSignals, TerminalPlatform, compose_host_fields,
        host_fields_from_parts,
    };
    let fixture: Value = serde_json::from_str(include_str!("fixtures/settings.json")).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("strategy.yaml");
    fs::write(&path, fixture["base"].as_str().unwrap()).unwrap();
    let host = compose_host_fields(&host_fields_from_parts(
        TerminalPlatform::Other,
        &[],
        3,
        &MachineSignals {
            memory_pressure: Some("normal".into()),
            load_per_core: Some(0.2),
        },
        &ExecutionGuardLimits::default(),
        &["codex".into()],
    ));
    assert_eq!(
        host["terminalChoices"],
        json!([{"value":"auto","label":"Automatic"}])
    );
    assert_eq!(host["machine"]["used"], json!(3));
    assert_eq!(host["planners"], json!(["codex"]));
    for (env, value, source) in [
        (None, "auto", "default"),
        (Some(""), "auto", "default"),
        (Some("orca"), "orca", "env PACER_BACKEND"),
        (Some("other"), "direct", "env PACER_BACKEND"),
    ] {
        let result = get_settings(&path, "default", env, &host).unwrap();
        for key in ["terminalChoices", "machine", "planners"] {
            assert_eq!(result[key], host[key]);
        }
        assert_eq!(
            result["keys"]["execution.backend"],
            json!({"value":value,"source":source})
        );
        assert_eq!(result["keys"].as_object().unwrap().len(), CONFIG_KEYS.len());
    }
    let before = fs::read_to_string(&path).unwrap();
    let install = SetOptions {
        integrations: Some("install"),
        ..SetOptions::default()
    };
    let error = set_setting(&path, "default", "planner", &json!("codex"), install).unwrap_err();
    assert_eq!(
        (error.code, error.message.as_str()),
        ("unavailable", PLANNER_INSTALL_UNAVAILABLE)
    );
    assert_eq!(fs::read_to_string(&path).unwrap(), before);
}

#[cfg(unix)]
#[test]
fn settings_writes_are_private_atomic_and_leave_no_temp_files() {
    use std::os::unix::fs::PermissionsExt;
    let fixture: Value = serde_json::from_str(include_str!("fixtures/settings.json")).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("strategy.yaml");
    fs::write(&path, fixture["base"].as_str().unwrap()).unwrap();
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o755)).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
    set_setting(
        &path,
        "default",
        "update_check",
        &json!(false),
        SetOptions::default(),
    )
    .unwrap();
    assert_eq!(
        fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(
        fs::metadata(dir.path()).unwrap().permissions().mode() & 0o777,
        0o700
    );
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    let bytes = fs::read(&path).unwrap();
    let result = set_setting(
        &path,
        "default",
        "update_check",
        &json!(false),
        SetOptions::default(),
    )
    .unwrap();
    assert_eq!(result["diff"], "");
    assert_eq!(fs::read(&path).unwrap(), bytes);
}

#[test]
fn missing_strategy_matches_typescript_error() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("missing.yaml");
    let expected = format!("no strategy found at {}", path.display());
    assert_eq!(
        get_settings(&path, "default", None, &json!({}))
            .unwrap_err()
            .message,
        expected
    );
    assert_eq!(
        set_setting(
            &path,
            "default",
            "update_check",
            &json!(false),
            SetOptions::default()
        )
        .unwrap_err()
        .message,
        expected
    );
    assert!(!path.exists());
}

#[test]
fn update_channel_defaults_round_trips_and_rejects_other_channels() {
    let fixture: Value = serde_json::from_str(include_str!("fixtures/settings.json")).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("strategy.yaml");
    fs::write(&path, fixture["base"].as_str().unwrap()).unwrap();
    let keys = |path: &std::path::Path| {
        get_settings(path, "default", None, &json!({})).unwrap()["keys"]["update_channel"].clone()
    };
    assert_eq!(keys(&path), json!({"value":"stable","source":"default"}));
    let set = set_setting(
        &path,
        "default",
        "update_channel",
        &json!("nightly"),
        SetOptions::default(),
    )
    .unwrap();
    assert_eq!(
        (set["value"].clone(), set["previous"].clone()),
        (json!("nightly"), json!("stable"))
    );
    assert_eq!(set["undo"], "pacer config set update_channel stable");
    assert!(
        fs::read_to_string(&path)
            .unwrap()
            .contains("\nupdate_channel: nightly\n")
    );
    assert_eq!(keys(&path)["value"], "nightly");
    let before = fs::read_to_string(&path).unwrap();
    let error = set_setting(
        &path,
        "default",
        "update_channel",
        &json!("beta"),
        SetOptions::default(),
    )
    .unwrap_err();
    assert_eq!(
        (error.code, error.message.as_str()),
        ("invalid_input", "update_channel must be stable or nightly")
    );
    assert_eq!(fs::read_to_string(&path).unwrap(), before);
}
