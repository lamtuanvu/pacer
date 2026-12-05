#![allow(clippy::unwrap_used, clippy::expect_used)]

use super::CallIssue;
use crate::{RegistryEnv, bundled::BundledRow, registry::PluginRegistry};
use pacer_foundation::Ctx;
use serde_json::json;
use std::{collections::HashMap, fs, path::PathBuf, sync::Mutex};

static HOME_ID: Mutex<usize> = Mutex::new(0);

fn home() -> (PathBuf, PathBuf) {
    let n = {
        let mut g = HOME_ID.lock().unwrap();
        *g += 1;
        *g
    };
    let root = std::env::temp_dir().join(format!("pacer-seal-test-{n}"));
    let pacer_home = root.join(".pacer");
    fs::create_dir_all(pacer_home.join("plugins")).unwrap();
    fs::create_dir_all(pacer_home.join("link")).unwrap();
    fs::write(
        pacer_home.join("link/latest.json"),
        r#"{"v":1,"seq":0,"at":0}"#,
    )
    .unwrap();
    fs::write(
        pacer_home.join("strategy.yaml"),
        "planner: claude-code\nproviders:\n  claude-code: {}\n",
    )
    .unwrap();
    (root, pacer_home)
}

fn ctx(root: &std::path::Path, pacer_home: &std::path::Path, env: HashMap<String, String>) -> Ctx {
    Ctx::with(root.to_path_buf(), pacer_home.to_path_buf(), env, 1.0)
}

fn bundled_rows(ids: &[&str]) -> Vec<BundledRow> {
    pacer_bundled::ordered()
        .into_iter()
        .filter(|(id, _, _)| ids.contains(id))
        .map(|(id, manifest, exe)| BundledRow::from_ordered(id, manifest, exe))
        .collect()
}

#[test]
fn bundled_spawn_runs_pacer_plugin_run() {
    let (root, pacer_home) = home();
    let env = HashMap::from([("PACER_BIN".into(), "/x/pacer".into())]);
    let ctx = ctx(&root, &pacer_home, env);
    let reg = PluginRegistry::new(
        bundled_rows(&["pacer-notify"]),
        RegistryEnv {
            pacer_exe: PathBuf::from("/x/pacer-core"),
            explicit_sibling: None,
            sibling_dir: Some(PathBuf::from("/x")),
            expected_version: "0.0.0".into(),
        },
    );
    let spec = reg.spawn_spec(&ctx, "pacer-notify").unwrap();
    assert_eq!(
        spec["argv"],
        json!(["/x/pacer", "plugin", "run", "pacer-notify"])
    );
    assert_eq!(spec["cwd"], json!(root.to_string_lossy()));
    let keys: Vec<_> = spec["env"].as_object().unwrap().keys().cloned().collect();
    assert_eq!(
        keys,
        [
            "HOME",
            "PACER_HOME",
            "PACER_PLUGIN_ID",
            "PACER_PLUGIN_PROTOCOL",
            "BUN_RUNTIME_TRANSPILER_CACHE_PATH",
        ]
    );
    let platform = if cfg!(target_os = "macos") {
        "darwin"
    } else if cfg!(target_os = "windows") {
        "win32"
    } else {
        std::env::consts::OS
    };
    assert_eq!(spec["hello"]["config"], json!({ "platform": platform }));
    assert_eq!(
        spec["hello"]["features"],
        json!([
            "chunkedResults",
            "httpBodyChunks",
            "fileWriteChunks",
            "plannerInstallTransactions",
            "policyObservations",
            "policyRedactionMetadata",
        ])
    );
}

#[test]
fn installed_spawn_runs_the_entry() {
    let (root, pacer_home) = home();
    let id = "acme-x";
    let dir = pacer_home.join("plugins").join(id);
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("pacer-plugin.json"),
        json!({
            "id": id,
            "version": "1.0.0",
            "publisher": "acme",
            "host": ">=1.0.0",
            "entry": "main.js",
            "contributes": {},
            "capabilities": [{ "name": "log" }],
        })
        .to_string(),
    )
    .unwrap();
    fs::write(
        pacer_home.join("strategy.yaml"),
        format!(
            "planner: claude-code\nproviders:\n  claude-code: {{}}\nplugins:\n  installed:\n    {id}:\n      version: \"1.0.0\"\n      capabilities:\n        - log\n"
        ),
    )
    .unwrap();
    let ctx = ctx(&root, &pacer_home, HashMap::new());
    let reg = PluginRegistry::new(bundled_rows(&[]), RegistryEnv::for_tests(&root));
    let spec = reg.spawn_spec(&ctx, id).unwrap();
    assert_eq!(spec["argv"], json!([dir.join("main.js").to_string_lossy()]));
    assert_eq!(spec["cwd"], json!(dir.to_string_lossy()));
    assert_eq!(spec["hello"]["grants"], json!(["log"]));
}

#[test]
fn disabled_plugin_has_no_spawn_spec() {
    let (root, pacer_home) = home();
    fs::write(
        pacer_home.join("strategy.yaml"),
        "planner: claude-code\nproviders:\n  claude-code: {}\nplugins:\n  disabled:\n    - pacer-notify\n",
    )
    .unwrap();
    let ctx = ctx(&root, &pacer_home, HashMap::new());
    let reg = PluginRegistry::new(
        bundled_rows(&["pacer-notify"]),
        RegistryEnv::for_tests(&root),
    );
    let err = reg.spawn_spec(&ctx, "pacer-notify").unwrap_err();
    assert_eq!(err.code, pacer_foundation::api::Code::PluginUnavailable);
    assert!(err.message.contains("disabled"));
}

#[test]
fn glob_read_paths_are_denied() {
    let (root, pacer_home) = home();
    let ctx = ctx(&root, &pacer_home, HashMap::new());
    let reg = PluginRegistry::new(
        bundled_rows(&["pacer-notify"]),
        RegistryEnv::for_tests(&root),
    );
    let issue = CallIssue {
        resources: Some(json!({
            "reads": [{ "path": "/a/*", "kind": "file" }],
            "commands": [],
        })),
        ..CallIssue::default()
    };
    let err = reg
        .call_authority(&ctx, "pacer-notify", "diagnostic.ping", &issue)
        .unwrap_err();
    assert_eq!(err.code, pacer_foundation::api::Code::CapabilityDenied);
}

#[test]
fn owning_call_for_usage_read() {
    let (root, pacer_home) = home();
    let ctx = ctx(&root, &pacer_home, HashMap::new());
    let reg = PluginRegistry::new(
        bundled_rows(&["pacer-notify"]),
        RegistryEnv::for_tests(&root),
    );
    let sealed = reg
        .call_authority(&ctx, "pacer-notify", "usage.read", &CallIssue::default())
        .unwrap();
    assert_eq!(sealed["owning"], json!(true));
    assert_eq!(
        sealed["resources"],
        json!({ "reads": [], "writes": [], "commands": [], "hosts": [] })
    );
}

#[test]
fn wildcard_http_only_for_installed_net_http() {
    let (root, pacer_home) = home();
    let id = "acme-net";
    let dir = pacer_home.join("plugins").join(id);
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("pacer-plugin.json"),
        json!({
            "id": id,
            "version": "1.0.0",
            "publisher": "acme",
            "host": ">=1.0.0",
            "entry": "main.js",
            "contributes": {},
            "capabilities": [{ "name": "net.http", "scopes": ["example.com"] }],
        })
        .to_string(),
    )
    .unwrap();
    fs::write(
        pacer_home.join("strategy.yaml"),
        format!(
            "planner: claude-code\nproviders:\n  claude-code: {{}}\nplugins:\n  installed:\n    {id}:\n      version: \"1.0.0\"\n      capabilities:\n        - net.http\n"
        ),
    )
    .unwrap();
    let ctx = ctx(&root, &pacer_home, HashMap::new());
    let reg = PluginRegistry::new(
        bundled_rows(&["pacer-notify"]),
        RegistryEnv::for_tests(&root),
    );
    let installed = reg
        .call_authority(&ctx, id, "diagnostic.ping", &CallIssue::default())
        .unwrap();
    assert_eq!(installed["explicitWildcardGrant"], json!(true));
    let bundled = reg
        .call_authority(
            &ctx,
            "pacer-notify",
            "diagnostic.ping",
            &CallIssue::default(),
        )
        .unwrap();
    assert_eq!(bundled["explicitWildcardGrant"], json!(false));
}

#[test]
fn sealed_orca_live_includes_provider_id() {
    let (root, pacer_home) = home();
    let ctx = ctx(&root, &pacer_home, HashMap::new());
    let reg = PluginRegistry::new(
        bundled_rows(&["pacer-exec-orca"]),
        RegistryEnv::for_tests(&root),
    );
    let issue = CallIssue {
        resources: Some(json!({
            "reads": [],
            "commands": [],
            "orcaLive": {
                "taskId": "t-1",
                "attempt": 1,
                "providerId": "pacer-exec-orca",
                "worker": "w1",
                "terminal": "term-1",
                "action": "inspect",
            },
        })),
        ..CallIssue::default()
    };
    let sealed = reg
        .call_authority(&ctx, "pacer-exec-orca", "diagnostic.ping", &issue)
        .unwrap();
    assert_eq!(
        sealed["resources"]["orcaLive"]["providerId"],
        json!("pacer-exec-orca")
    );
}

#[test]
fn relative_command_argv0_uses_dedicated_denial() {
    let (root, pacer_home) = home();
    let ctx = ctx(&root, &pacer_home, HashMap::new());
    let reg = PluginRegistry::new(
        bundled_rows(&["pacer-notify"]),
        RegistryEnv::for_tests(&root),
    );
    let issue = CallIssue {
        resources: Some(json!({
            "reads": [],
            "commands": [{ "argv": ["echo", "hi"], "timeoutMs": 1000 }],
        })),
        ..CallIssue::default()
    };
    let err = reg
        .call_authority(&ctx, "pacer-notify", "diagnostic.ping", &issue)
        .unwrap_err();
    assert_eq!(err.code, pacer_foundation::api::Code::CapabilityDenied);
    assert!(
        err.message
            .contains("argv[0] must be an exact absolute path")
    );
}

#[test]
fn owner_call_splits_host_and_caller_methods() {
    let (root, pacer_home) = home();
    let version = crate::registry::package_version();
    let sibling = root.join("pacer-assistant-pacer");
    fs::write(&sibling, format!("#!/bin/sh\necho pacer {version}\n")).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&sibling, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let mut env = HashMap::new();
    env.insert(
        "PACER_ASSISTANT_PACER_BIN".into(),
        sibling.to_string_lossy().into_owned(),
    );
    let ctx = ctx(&root, &pacer_home, env);
    let rows = bundled_rows(&["assistant-pacer"]);
    let reg = PluginRegistry::new(
        rows,
        RegistryEnv {
            pacer_exe: root.join("pacer-core"),
            explicit_sibling: Some(sibling),
            sibling_dir: Some(root.clone()),
            expected_version: version.into(),
        },
    );
    let call = reg
        .owner_call(
            &ctx,
            "assistant-pacer",
            "assistant.reply",
            json!({}),
            None,
            &CallIssue::default(),
        )
        .unwrap();
    assert!(
        call.host_methods
            .contains(&"capability.secrets.resolve".into())
    );
    assert!(
        call.host_methods
            .contains(&"capability.identity.sign".into())
    );
    assert_eq!(call.caller_methods, vec!["capability.assistant.tool"]);
}
