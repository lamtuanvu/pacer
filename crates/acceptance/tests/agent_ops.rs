//! S4.5 scenarios: the agent commands and operations answered natively with the core off, in a
//! temp HOME and PACER_HOME. The service manager and every agent CLI are recording stubs first on
//! PATH; no scenario reaches a real one, a real agent folder or the maintainer's install.
#![cfg(feature = "test-seams")]
use pacer_acceptance::{Opts, Recipe, Sandbox};
use serde_json::{Value, json};
use std::{fs, path::Path};

fn sandbox() -> Sandbox {
    let mut sb = Sandbox::new(Opts::core_off());
    sb.stub("launchctl", Recipe::Broken);
    sb.stub("systemctl", Recipe::Broken);
    for name in ["claude", "codex", "cursor-agent", "opencode"] {
        sb.stub_script(
            name,
            &format!(
                "#!/bin/sh\necho \"{name} $*\" >> \"$HOME/cli-calls.log\"\n[ \"$1\" = \"--version\" ] && {{ echo 1.0.0; exit 0; }}\nexit 1\n"
            ),
        );
    }
    // The command the connect writes into hooks: a stable stand-in, never a development build.
    let stable = sb.scratch("stable-pacer").join("pacer");
    fs::write(&stable, "#!/bin/sh\nexit 0\n").unwrap_or_else(|e| panic!("{e}"));
    sb.set_env("PACER_BIN", &stable.to_string_lossy());
    sb
}

fn cli_calls(sb: &Sandbox) -> String {
    fs::read_to_string(sb.home().join("cli-calls.log")).unwrap_or_default()
}

fn text(sb: &Sandbox, rel: &str) -> String {
    fs::read_to_string(sb.home().join(rel)).unwrap_or_default()
}

/// Every file under `dir`, with its text: what an executor refusal must leave exactly as it was.
fn snapshot(dir: &Path) -> Vec<(String, String)> {
    fn walk(root: &Path, dir: &Path, out: &mut Vec<(String, String)>) {
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(root, &path, out);
            } else {
                out.push((
                    path.strip_prefix(root)
                        .unwrap_or(&path)
                        .display()
                        .to_string(),
                    fs::read_to_string(&path).unwrap_or_default(),
                ));
            }
        }
    }
    let mut out = Vec::new();
    walk(dir, dir, &mut out);
    out.sort();
    out
}

const EXECUTOR_TEXT: &str = "rewrites real agent folders; run this outside a delegated task.";

/// 1: an executor session, by role or by working directory, is refused by every connect verb and
/// by the connect operations; nothing is written and no agent CLI runs.
#[test]
fn s4_5_1_an_executor_session_cannot_connect_undo_or_disconnect() {
    let mut sb = sandbox();
    let service = sb.serve();
    let before = snapshot(&sb.home());
    // By working directory: a task worktree under the data home.
    let worktree = sb
        .pacer_home()
        .join("worktrees/repo/t-20261210-120000-abcd");
    fs::create_dir_all(&worktree).unwrap_or_else(|e| panic!("{e}"));
    for args in [
        &["install", "codex"][..],
        &["uninstall", "codex"],
        &["integrations", "refresh"],
    ] {
        let out = sb.cli_in(&worktree, args);
        assert_eq!(out.code, 2, "{args:?}: {}", out.stderr);
        assert!(
            out.stderr.contains(EXECUTOR_TEXT),
            "{args:?}: {}",
            out.stderr
        );
    }
    drop(service);
    // By role.
    sb.set_env("PACER_ROLE", "executor");
    for args in [
        &["install", "claude-code"][..],
        &["uninstall", "claude-code"],
        &["integrations", "refresh", "--json"],
    ] {
        let out = sb.cli(args);
        assert_eq!(out.code, 2, "{args:?}: {}", out.stderr);
        assert!(out.stderr.contains("PACER_ROLE=executor"), "{}", out.stderr);
    }
    let service = sb.serve();
    for (op, params) in [
        ("agent.connect", json!({"agent": "codex", "consent": true})),
        ("agent.undo", json!({"agent": "codex", "consent": true})),
        ("agent.disconnect", json!({"agent": "codex"})),
    ] {
        let reply = sb.http(&service, op, params);
        assert_eq!(reply.status, 403, "{op}: {}", reply.json());
    }
    assert_eq!(snapshot(&sb.home()), before, "nothing was written");
    assert!(cli_calls(&sb).is_empty(), "no agent CLI ran");
}

/// 2: `agent.detect` run twice probes once; the second answer comes from the cache file.
#[test]
fn s4_5_2_agent_detect_is_served_from_its_cache_the_second_time() {
    let sb = sandbox();
    // Cursor's CLI identity is read fresh on every call (its version can change under one path);
    // without one the whole second answer is the cache's.
    fs::remove_file(sb.stubs_dir().join("cursor-agent")).unwrap_or_else(|e| panic!("{e}"));
    let service = sb.serve();
    let first = sb.http(&service, "agent.detect", json!({})).json()["result"].clone();
    let rows = first.as_array().unwrap_or_else(|| panic!("{first}"));
    let claude = rows
        .iter()
        .find(|r| r["agent"] == "claude-code")
        .unwrap_or(&Value::Null);
    assert_eq!(claude["found"], true, "{first}");
    assert_eq!(claude["version"], "1.0.0");
    let probes = cli_calls(&sb).lines().count();
    assert!(
        probes == 3,
        "one probe per found agent CLI: {}",
        cli_calls(&sb)
    );
    assert!(
        fs::read_dir(sb.pacer_home().join("cache"))
            .map(|d| d
                .flatten()
                .any(|e| e.file_name().to_string_lossy().starts_with("agent-detect-")))
            .unwrap_or(false)
    );
    let second = sb.http(&service, "agent.detect", json!({})).json()["result"].clone();
    assert_eq!(second, first);
    assert_eq!(
        cli_calls(&sb).lines().count(),
        probes,
        "no probe on the second call"
    );
}

/// 3: install, refresh and uninstall as commands; the refresh reports one row per connected
/// integration, exits 1 on a conflict and keeps the person's edit.
#[test]
fn s4_5_3_install_refresh_and_uninstall_commands() {
    let mut sb = sandbox();
    fs::create_dir_all(sb.home().join(".codex")).unwrap_or_else(|e| panic!("{e}"));
    fs::write(sb.home().join(".codex/AGENTS.md"), "My notes.\n").unwrap_or_else(|e| panic!("{e}"));
    let out = sb.cli(&["install", "codex"]);
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert!(
        out.stdout.contains("edited ")
            && out.stdout.ends_with("Undo with: pacer uninstall codex\n"),
        "{}",
        out.stdout
    );
    assert!(text(&sb, ".codex/AGENTS.md").starts_with("My notes."));
    for bad in [
        &["install"][..],
        &["install", "grok"],
        &["install", "codex", "--bogus"],
        &["uninstall", "codex", "x"],
    ] {
        let out = sb.cli(bad);
        assert_eq!(out.code, 2, "{bad:?}: {}", out.stderr);
    }
    // The first refresh records the install's fingerprint; the text form lists one line per row.
    let out = sb.cli(&["integrations", "refresh"]);
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert_eq!(out.stdout, "codex: refreshed\n");
    let out = sb.cli(&["integrations", "refresh", "--json"]);
    let rows: Value =
        serde_json::from_str(&out.stdout).unwrap_or_else(|e| panic!("{e}: {}", out.stdout));
    assert_eq!(rows, json!([{"target": "codex", "state": "current"}]));
    assert_eq!(out.code, 0);
    // A newer binary: the hooks name it, the row says refreshed.
    let newer = sb.scratch("newer-pacer").join("pacer");
    fs::write(&newer, "#!/bin/sh\nexit 0\n").unwrap_or_else(|e| panic!("{e}"));
    sb.set_env("PACER_BIN", &newer.to_string_lossy());
    let out = sb.cli(&["integrations", "refresh", "--json"]);
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert_eq!(
        serde_json::from_str::<Value>(&out.stdout).unwrap_or_default()[0]["state"],
        "refreshed"
    );
    assert!(text(&sb, ".codex/hooks.json").contains("newer-pacer"));
    // An edit inside what pacer manages is a conflict: exit 1, the edit stays.
    let managed =
        text(&sb, ".codex/AGENTS.md").replacen("This applies only", "Mine: applies only", 1);
    fs::write(sb.home().join(".codex/AGENTS.md"), &managed).unwrap_or_else(|e| panic!("{e}"));
    let evenerer = sb.scratch("even-newer-pacer").join("pacer");
    fs::write(&evenerer, "#!/bin/sh\nexit 0\n").unwrap_or_else(|e| panic!("{e}"));
    sb.set_env("PACER_BIN", &evenerer.to_string_lossy());
    let out = sb.cli(&["integrations", "refresh", "--json"]);
    assert_eq!(out.code, 1, "{}", out.stdout);
    let rows: Value =
        serde_json::from_str(&out.stdout).unwrap_or_else(|e| panic!("{e}: {}", out.stdout));
    assert_eq!(rows[0]["state"], "conflict");
    assert_eq!(rows[0]["code"], "conflict");
    assert_eq!(text(&sb, ".codex/AGENTS.md"), managed);
    // Uninstall restores the original text where the file was untouched by the person.
    let out = sb.cli(&["uninstall", "codex"]);
    assert_eq!(out.code, 0, "{}", out.stderr);
    let out = sb.cli(&["uninstall", "codex"]);
    assert_eq!(out.code, 1);
    assert_eq!(out.stderr, "pacer: codex is not installed\n");
    assert!(
        cli_calls(&sb).is_empty(),
        "no agent CLI ran for a connect without --mcp"
    );
}

/// 4: the web app's call order: preview, then connect with consent and the revision. The result
/// carries the undo offer, and undo with it restores the files.
#[test]
fn s4_5_4_preview_then_connect_carries_the_undo_offer() {
    let sb = sandbox();
    fs::create_dir_all(sb.home().join(".cursor")).unwrap_or_else(|e| panic!("{e}"));
    let service = sb.serve();
    let preview = sb
        .http(&service, "agent.preview", json!({"agent": "cursor"}))
        .json()["result"]
        .clone();
    let revision = preview["revision"].clone();
    let done = sb
        .http(
            &service,
            "agent.connect",
            json!({"agent": "cursor", "consent": true, "preview_revision": revision}),
        )
        .json()["result"]
        .clone();
    assert_eq!(done["undo"]["available"], true, "{done}");
    assert!(done["undo"]["revision"].is_string());
    let undone = sb
        .http(&service, "agent.undo", json!({"agent": "cursor", "consent": true, "preview_revision": done["undo"]["revision"]}))
        .json()["result"].clone();
    assert!(undone["removed"].is_array(), "{undone}");
}

/// 5: `agent.disconnect` removes the record of a strategy account too (`codex#work`), which the
/// TypeScript version left connected.
#[test]
fn s4_5_5_disconnect_removes_the_record_of_an_account() {
    let mut sb = sandbox();
    let home = sb.home().to_string_lossy().into_owned();
    fs::write(
        sb.pacer_home().join("strategy.yaml"),
        format!("planner: codex#work\naccounts:\n  work:\n    kind: codex\n    home: {home}/work-codex\nrunners:\n  codex#work: {{}}\n"),
    )
    .unwrap_or_else(|e| panic!("{e}"));
    let service = sb.serve();
    let preview = sb
        .http(&service, "agent.preview", json!({"agent": "codex"}))
        .json()["result"]
        .clone();
    let reply = sb.http(
        &service,
        "agent.connect",
        json!({"agent": "codex", "consent": true, "preview_revision": preview["revision"]}),
    );
    assert_eq!(reply.status, 200, "{}", reply.json());
    assert!(sb.home().join("work-codex/skills/pacer/SKILL.md").exists());
    let gone = sb.http(&service, "agent.disconnect", json!({"agent": "codex"}));
    assert_eq!(gone.status, 200, "{}", gone.json());
    assert!(
        gone.json()["result"]["removed"]
            .as_array()
            .is_some_and(|r| !r.is_empty())
    );
    assert!(!sb.home().join("work-codex/skills/pacer/SKILL.md").exists());
    let manifest =
        fs::read_to_string(sb.pacer_home().join("install-manifest.json")).unwrap_or_default();
    assert!(!manifest.contains("codex#work"), "{manifest}");
    // A loadable strategy makes the status timer try the plugin readers once (S1.5 removes this).
    assert!(sb.wait_until(std::time::Duration::from_secs(90), || {
        !sb.core_skips().is_empty()
    }));
    sb.allow_core_reach("plugin core link");
}
