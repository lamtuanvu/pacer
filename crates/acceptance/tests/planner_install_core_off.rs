#![cfg(feature = "test-seams")]
#![allow(clippy::unwrap_used, clippy::expect_used)]
//! M3 A4 (S1-X13): `config.set planner` with `integrations: "install"` runs the agent-connect
//! transaction natively with the core off, in a temporary HOME with stub agent CLIs.
use pacer_acceptance::{Opts, Recipe, Sandbox};
use serde_json::{Value, json};
use std::fs;

const STRATEGY: &str = "planner: claude-code\naccounts:\n  claude: {kind: claude, usage: unmetered, usage_source: unmetered}\n  codex: {kind: codex, usage: unmetered, usage_source: unmetered}\n  cursor: {kind: cursor, usage: unmetered, usage_source: unmetered}\n  ext: {kind: endpoint, usage: unmetered, model: ext/mx}\nrunners:\n  claude-code: {}\n  \"opencode#ext\": {model: ext/mx}\nrouting:\n  - default: [claude-code]\n";

fn sandbox() -> Sandbox {
    sandbox_with(STRATEGY)
}

fn sandbox_with(strategy: &str) -> Sandbox {
    let mut sb = Sandbox::new(Opts {
        strategy_yaml: Some(strategy.into()),
        ..Opts::core_off()
    });
    for name in [
        "launchctl",
        "systemctl",
        "claude",
        "codex",
        "cursor",
        "cursor-agent",
        "opencode",
    ] {
        sb.stub(name, Recipe::Broken);
    }
    let stable = sb.home().join("pacer-stub");
    fs::write(&stable, "fixture").unwrap();
    sb.set_env("PACER_BIN", &stable.to_string_lossy());
    sb
}

fn set(
    sb: &Sandbox,
    service: &pacer_acceptance::Service,
    value: &str,
    integrations: &str,
) -> Value {
    sb.http(
        service,
        "config.set",
        json!({"key": "planner", "value": value, "integrations": integrations}),
    )
    .json()
}

fn strategy(sb: &Sandbox) -> String {
    fs::read_to_string(sb.pacer_home().join("strategy.yaml")).unwrap()
}

#[test]
fn every_planner_installs_and_retires_the_previous_one_with_the_core_off() {
    let sb = sandbox();
    let service = sb.serve_ready();
    for (value, folder) in [
        ("codex", ".codex"),
        ("cursor", ".cursor"),
        ("opencode#ext", ".config/opencode"),
        ("claude-code", ".claude"),
    ] {
        let body = set(&sb, &service, value, "install");
        assert_eq!(body["result"]["key"], "planner", "{body}");
        assert!(
            body["result"]["diff"]
                .as_str()
                .unwrap()
                .contains("+planner:"),
            "{body}"
        );
        assert!(
            sb.home().join(folder).is_dir(),
            "{value}: no {folder}\n{body}"
        );
        assert!(
            strategy(&sb).contains(&format!("planner: {value}")),
            "{value}"
        );
    }
    // Each hop retired its predecessor: only the last planner still names itself in its folder.
    for gone in [".codex", ".cursor"] {
        assert!(
            !mentions(&sb.home().join(gone), "--planner"),
            "{gone} kept pacer"
        );
    }
    assert!(mentions(
        &sb.home().join(".claude"),
        "--planner claude-code"
    ));
    assert!(!sb.marker_present(), "the core tripwire ran");
}

fn tree(dir: &std::path::Path) -> String {
    let mut out = String::new();
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        out.push_str(&format!("{}\n", path.display()));
        if path.is_dir() {
            out.push_str(&tree(&path));
        }
    }
    out
}

fn mentions(dir: &std::path::Path, needle: &str) -> bool {
    let Ok(entries) = fs::read_dir(dir) else {
        return false;
    };
    entries.flatten().any(|entry| {
        let path = entry.path();
        if path.is_dir() {
            mentions(&path, needle)
        } else {
            fs::read_to_string(&path).is_ok_and(|text| text.contains(needle))
        }
    })
}

#[test]
fn a_failed_install_rolls_the_strategy_back() {
    let sb = sandbox();
    let service = sb.serve_ready();
    let before = strategy(&sb);
    // A file where the agent folder belongs makes the connect fail.
    fs::write(sb.home().join(".codex"), "not a folder").unwrap();
    let body = set(&sb, &service, "codex", "install");
    assert!(body["error"].is_object(), "{body}");
    assert_eq!(strategy(&sb), before);
    assert!(!sb.marker_present(), "the core tripwire ran");
}

#[test]
fn skip_and_an_unchanged_planner_install_nothing() {
    let sb = sandbox();
    let service = sb.serve_ready();
    let body = set(&sb, &service, "codex", "skip");
    assert_eq!(body["result"]["key"], "planner", "{body}");
    assert!(!sb.home().join(".codex").exists());
    // The strategy now names codex: installing it again is a no-op edit.
    let same = set(&sb, &service, "codex", "install");
    assert_eq!(same["result"]["diff"], "", "{same}");
    assert!(!sb.home().join(".codex").exists());
    let missing = sb
        .http(
            &service,
            "config.set",
            json!({"key": "planner", "value": "claude-code"}),
        )
        .json();
    assert_eq!(missing["error"]["code"], "invalid_input", "{missing}");
}

const PLUGIN_STRATEGY: &str = "planner: claude-code\naccounts:\n  claude: {kind: claude, usage: unmetered, usage_source: unmetered}\n  codex: {kind: codex, usage: unmetered, usage_source: unmetered}\n  cursor: {kind: cursor, usage: unmetered, usage_source: unmetered}\nrunners:\n  claude-code: {}\nrouting:\n  - default: [claude-code]\nplugins:\n  installed:\n    fx-skills: {version: 1.0.0, capabilities: [], agentSkills: [tool]}\n";

/// An enabled plugin with one skill whose text was taken when it was enabled.
fn plugin_with_skill(sb: &Sandbox) {
    let dir = sb.pacer_home().join("plugins/fx-skills");
    fs::create_dir_all(&dir).unwrap();
    use std::os::unix::fs::PermissionsExt;
    for private in [dir.parent().unwrap(), dir.as_path()] {
        fs::set_permissions(private, fs::Permissions::from_mode(0o700)).unwrap();
    }
    fs::write(
        dir.join("pacer-plugin.json"),
        json!({"id":"fx-skills","version":"1.0.0","publisher":"fixture","host":">=1.13.0","entry":"run.sh","capabilities":[],
            "contributes":{"agentSkill":{"skills":[{"name":"tool","description":"A tool.","file":"tool.md"}]}}})
        .to_string(),
    )
    .unwrap();
    fs::write(dir.join("run.sh"), "#!/bin/sh\nexit 97\n").unwrap();
    fs::write(dir.join("tool.md"), "# unused\n").unwrap();
    fs::set_permissions(
        dir.join("pacer-plugin.json"),
        fs::Permissions::from_mode(0o600),
    )
    .unwrap();
    fs::set_permissions(dir.join("tool.md"), fs::Permissions::from_mode(0o600)).unwrap();
    fs::set_permissions(dir.join("run.sh"), fs::Permissions::from_mode(0o700)).unwrap();
    fs::create_dir_all(sb.pacer_home().join("plugin-skills")).unwrap();
    fs::write(
        sb.pacer_home().join("plugin-skills/fx-skills.json"),
        json!({"schema":1,"version":"1.0.0","skills":[{"name":"tool","description":"A tool.","body":"# fx tool skill body\n"}],"skipped":[]})
            .to_string(),
    )
    .unwrap();
}

#[test]
fn plugin_skills_follow_the_planner_and_are_retired_with_it() {
    let sb = sandbox_with(PLUGIN_STRATEGY);
    plugin_with_skill(&sb);
    let service = sb.serve_ready();
    let listed = sb.http(&service, "plugin.list", json!({})).body;
    let body = set(&sb, &service, "codex", "install");
    assert_eq!(body["result"]["key"], "planner", "{body}");
    assert!(
        mentions(&sb.home().join(".codex"), "fx tool skill body"),
        "{listed}\n{body}"
    );
    let body = set(&sb, &service, "cursor", "install");
    assert_eq!(body["result"]["key"], "planner", "{body}");
    assert!(mentions(&sb.home().join(".cursor"), "fx tool skill body"));
    assert!(
        !mentions(&sb.home().join(".codex"), "fx tool skill body"),
        "the old planner kept the plugin skill"
    );
    assert!(!sb.marker_present(), "the core tripwire ran");
}

const DESIGN_MARK: &str = "# Design on pacer's canvas";

/// `STRATEGY` with the bundled pacer-design plugin's `plugins` block as given.
fn design_strategy(plugins: &str) -> String {
    format!("{STRATEGY}plugins:\n{plugins}")
}

/// The grant `canvas enable design` records: it must cover the manifest, as the TypeScript registry requires.
const DESIGN_ON: &str = "  installed:\n    pacer-design: {version: 0.1.0, capabilities: [fs.tree, canvas.projects], surfaces: [], policy: false, workflows: [design, design-single, design-three], mcpTools: [check, critique-rubric, handoff, system-init, system-read, verify], commands: [check, critique-rubric, handoff, system-init, system-read, verify], agentSkills: [pacer-design], canvasChecks: [design]}\n";

#[test]
fn the_bundled_design_skill_is_installed_when_on_and_kept_across_a_connect() {
    let sb = sandbox_with(&design_strategy(DESIGN_ON));
    let service = sb.serve_ready();
    let body = set(&sb, &service, "codex", "install");
    assert_eq!(body["result"]["key"], "planner", "{body}");
    assert!(
        mentions(&sb.home().join(".codex"), DESIGN_MARK),
        "no design skill after the first connect\n{body}"
    );
    // A connect to the same planner again must not retire the skill the person turned on.
    let body = set(&sb, &service, "codex", "install");
    assert_eq!(body["result"]["key"], "planner", "{body}");
    assert!(
        mentions(&sb.home().join(".codex"), DESIGN_MARK),
        "the second connect retired the design skill\n{body}"
    );
    // It follows the planner like any plugin skill.
    let body = set(&sb, &service, "cursor", "install");
    assert_eq!(body["result"]["key"], "planner", "{body}");
    assert!(mentions(&sb.home().join(".cursor"), DESIGN_MARK));
    assert!(!mentions(&sb.home().join(".codex"), DESIGN_MARK));
    assert!(!sb.marker_present(), "the core tripwire ran");
}

#[test]
fn the_bundled_design_skill_is_absent_when_off_or_disabled() {
    // Off by default: a fresh install has no design skill.
    let sb = sandbox();
    let service = sb.serve_ready();
    let body = set(&sb, &service, "codex", "install");
    assert_eq!(body["result"]["key"], "planner", "{body}");
    assert!(!mentions(&sb.home().join(".codex"), DESIGN_MARK));
    // Installed but disabled: absent too.
    let sb = sandbox_with(&design_strategy(&format!(
        "{DESIGN_ON}  disabled: [pacer-design]\n"
    )));
    let service = sb.serve_ready();
    let body = set(&sb, &service, "codex", "install");
    assert_eq!(body["result"]["key"], "planner", "{body}");
    assert!(!mentions(&sb.home().join(".codex"), DESIGN_MARK), "{body}");
}

#[test]
fn a_disabled_planner_bundle_refuses_like_a_missing_provider() {
    let sb = sandbox_with(&format!(
        "{STRATEGY}plugins:\n  disabled: [pacer-planners]\n"
    ));
    let service = sb.serve_ready();
    let before = strategy(&sb);
    let body = set(&sb, &service, "codex", "install");
    assert_eq!(body["error"]["code"], "plugin_unavailable", "{body}");
    assert!(
        body["error"]["message"]
            .as_str()
            .unwrap()
            .contains("planner plugin unavailable: codex"),
        "{body}"
    );
    assert_eq!(strategy(&sb), before);
    assert!(!sb.home().join(".codex").exists());
}

#[test]
fn endpoint_planners_sharing_one_folder_install_the_new_one_last() {
    let both = STRATEGY.replace(
        "  ext: {kind: endpoint, usage: unmetered, model: ext/mx}\n",
        "  ext: {kind: endpoint, usage: unmetered, model: ext/mx}\n  ext2: {kind: endpoint, usage: unmetered, model: ext/my}\n",
    );
    let sb = sandbox_with(&both);
    let service = sb.serve_ready();
    let first = set(&sb, &service, "opencode#ext", "install");
    assert_eq!(first["result"]["key"], "planner", "{first}");
    let second = set(&sb, &service, "opencode#ext2", "install");
    assert_eq!(second["result"]["key"], "planner", "{second}");
    // The shared folder was retired with the old record and written again for the new one.
    let folder = sb.home().join(".config/opencode");
    assert!(
        folder.join("skills/pacer/SKILL.md").is_file(),
        "{}",
        tree(&sb.home())
    );
    let manifest: Value = serde_json::from_str(
        &fs::read_to_string(sb.pacer_home().join("install-manifest.json")).unwrap(),
    )
    .unwrap();
    let keys: Vec<&String> = manifest["planners"].as_object().unwrap().keys().collect();
    assert_eq!(keys, ["opencode#ext2"], "{manifest}");
}

/// Every file under `dir` with its bytes.
fn contents(dir: &std::path::Path) -> std::collections::BTreeMap<std::path::PathBuf, Vec<u8>> {
    let mut out = std::collections::BTreeMap::new();
    for entry in fs::read_dir(dir).unwrap().flatten() {
        let path = entry.path();
        if path.is_dir() {
            out.extend(contents(&path));
        } else {
            out.insert(path.clone(), fs::read(&path).unwrap());
        }
    }
    out
}

/// A strategy file nobody can read names no planner that may write: `registry.find` throws in
/// TypeScript, so the verbs change nothing. A bundle that is off refuses the same way.
#[test]
fn the_cli_changes_no_agent_folder_while_the_planners_are_off_or_the_strategy_is_unreadable() {
    let disabled = format!("{STRATEGY}plugins:\n  disabled: [pacer-planners]\n");
    let broken = "plugins:\n  disabled: [pacer-planners\nplanner: {{{\n";
    for (label, text) in [("disabled", disabled.as_str()), ("broken", broken)] {
        // Nothing is created by an install.
        let sb = sandbox();
        let path = sb.pacer_home().join("strategy.yaml");
        fs::write(&path, text).unwrap();
        let out = sb.cli(&["install", "claude-code"]);
        assert_eq!(out.code, 1, "{label}: {} {}", out.stdout, out.stderr);
        assert_eq!(
            out.stderr.contains("invalid strategy"),
            label == "broken",
            "{}",
            out.stderr
        );
        assert!(!sb.home().join(".claude").exists(), "{label}");
        assert!(!sb.pacer_home().join("install-manifest.json").exists());
    }
    // An installed integration is neither removed nor refreshed.
    let sb = sandbox();
    let path = sb.pacer_home().join("strategy.yaml");
    let out = sb.cli(&["install", "claude-code"]);
    assert_eq!(out.code, 0, "{} {}", out.stdout, out.stderr);
    let before = contents(&sb.home().join(".claude"));
    fs::write(&path, broken).unwrap();
    let out = sb.cli(&["uninstall", "claude-code"]);
    assert_eq!(out.code, 1, "{} {}", out.stdout, out.stderr);
    assert!(out.stderr.contains("invalid strategy"), "{}", out.stderr);
    assert_eq!(contents(&sb.home().join(".claude")), before);
    let out = sb.cli(&["integrations", "refresh"]);
    let text = format!("{}{}", out.stdout, out.stderr);
    assert_eq!(out.code, 1, "{text}");
    assert!(
        text.contains("claude-code") && text.contains("invalid strategy"),
        "{text}"
    );
    assert_eq!(contents(&sb.home().join(".claude")), before);
}
