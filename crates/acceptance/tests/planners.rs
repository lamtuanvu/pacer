//! S4.4 scenarios: the native planners for Codex, Cursor, OpenCode and Claude Code answer
//! `agent.*` with the core off, in a temp HOME and PACER_HOME. The agent CLIs and the service
//! manager are recording stubs; no scenario may reach a real one.
#![cfg(feature = "test-seams")]
use pacer_acceptance::{Opts, Recipe, Sandbox, Service};
use serde_json::{Value, json};
use std::{fs, path::PathBuf};

fn sandbox() -> Sandbox {
    let sb = Sandbox::new(Opts::core_off());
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
    sb
}

fn cli_calls(sb: &Sandbox) -> String {
    fs::read_to_string(sb.home().join("cli-calls.log")).unwrap_or_default()
}

fn write(sb: &Sandbox, rel: &str, text: &str) -> PathBuf {
    let path = sb.home().join(rel);
    fs::create_dir_all(path.parent().unwrap_or(&path)).unwrap_or_else(|e| panic!("{e}"));
    fs::write(&path, text).unwrap_or_else(|e| panic!("{e}"));
    path
}

fn text(sb: &Sandbox, rel: &str) -> String {
    fs::read_to_string(sb.home().join(rel)).unwrap_or_default()
}

fn ok(sb: &Sandbox, service: &Service, op: &str, params: Value) -> Value {
    let reply = sb.http(service, op, params);
    let body = reply.json();
    assert_eq!(reply.status, 200, "{op}: {body}");
    body["result"].clone()
}

fn connect(sb: &Sandbox, service: &Service, agent: &str) -> Value {
    let preview = ok(sb, service, "agent.preview", json!({"agent": agent}));
    ok(
        sb,
        service,
        "agent.connect",
        json!({"agent": agent, "consent": true, "preview_revision": preview["revision"]}),
    )
}

struct Case {
    agent: &'static str,
    seed: &'static [(&'static str, &'static str)],
    user_marker: &'static str,
    /// A file and text only pacer's entries contain.
    pacer_marker: (&'static str, &'static str),
}

const CASES: &[Case] = &[
    Case {
        agent: "codex",
        seed: &[
            (
                ".codex/config.toml",
                "# Retain user comment\nmodel = \"fixture-model\"\n[mcp_servers.other]\ncommand = \"other\"\n",
            ),
            (
                ".codex/hooks.json",
                "{\"hooks\":{\"SessionStart\":[{\"hooks\":[{\"type\":\"command\",\"command\":\"other-codex\"}]}]}}\n",
            ),
            (
                ".codex/AGENTS.md",
                "# User instructions\n\nKeep this text.\n",
            ),
        ],
        user_marker: "other-codex",
        pacer_marker: (".codex/hooks.json", "--planner codex"),
    },
    Case {
        agent: "cursor",
        seed: &[
            (
                ".cursor/mcp.json",
                "{\n  \"mcpServers\": {\n    \"other\": { \"command\": \"other\", \"args\": [] }\n  }\n}\n",
            ),
            (
                ".cursor/hooks.json",
                "{\n  \"version\": 1,\n  \"hooks\": { \"sessionStart\": [ { \"command\": \"other-cursor\" } ] }\n}\n",
            ),
        ],
        user_marker: "other-cursor",
        pacer_marker: (".cursor/hooks.json", "--planner cursor"),
    },
    Case {
        agent: "opencode",
        seed: &[
            (
                ".config/opencode/opencode.jsonc",
                "{\n  // Keep this comment\n  \"mcp\": {\"context7\": {\"type\": \"remote\", \"url\": \"https://example.com/mcp\"},},\n  \"theme\": \"dark\",\n}\n",
            ),
            (".config/opencode/AGENTS.md", "# mine\n"),
        ],
        user_marker: "# mine",
        pacer_marker: (".config/opencode/skills/pacer/SKILL.md", "pacer"),
    },
];

/// 1: each agent's preview writes nothing, connect adds pacer's entries beside the user's, and undo
/// returns every file to its bytes.
#[test]
fn s4_4_1_preview_connect_undo_over_a_users_config() {
    for case in CASES {
        let sb = sandbox();
        for (rel, body) in case.seed {
            write(&sb, rel, body);
        }
        let service = sb.serve();
        let preview = ok(&sb, &service, "agent.preview", json!({"agent": case.agent}));
        assert_eq!(preview["agent"], case.agent, "{preview}");
        for (rel, body) in case.seed {
            assert_eq!(
                &text(&sb, rel),
                body,
                "{}: preview writes nothing",
                case.agent
            );
        }
        let done = connect(&sb, &service, case.agent);
        assert_eq!(done["undo"]["available"], true, "{done}");
        assert!(
            text(&sb, case.pacer_marker.0).contains(case.pacer_marker.1),
            "{}: pacer's entry is there",
            case.agent
        );
        let all: String = case.seed.iter().map(|(rel, _)| text(&sb, rel)).collect();
        assert!(
            all.contains(case.user_marker),
            "{}: user entry kept",
            case.agent
        );
        let undone = ok(
            &sb,
            &service,
            "agent.undo",
            json!({"agent": case.agent, "consent": true, "preview_revision": done["undo"]["revision"]}),
        );
        let changed = |k: &str| undone[k].as_array().is_some_and(|r| !r.is_empty());
        assert!(changed("restored") || changed("removed"), "{undone}");
        for (rel, body) in case.seed {
            assert_eq!(
                &text(&sb, rel),
                body,
                "{}: undo restores the bytes",
                case.agent
            );
        }
        for dir in [".codex", ".cursor", ".config/opencode"] {
            assert!(
                !sb.home().join(dir).join("skills/pacer/SKILL.md").exists(),
                "{}: the skill file is removed",
                case.agent
            );
        }
        assert_eq!(cli_calls(&sb), "", "{}: no agent CLI ran", case.agent);
    }
}

/// 2: disconnect takes pacer out and leaves the user's own entries.
#[test]
fn s4_4_2_disconnect_leaves_the_users_entries() {
    for case in CASES {
        let sb = sandbox();
        for (rel, body) in case.seed {
            write(&sb, rel, body);
        }
        let service = sb.serve();
        connect(&sb, &service, case.agent);
        let removed = ok(
            &sb,
            &service,
            "agent.disconnect",
            json!({"agent": case.agent}),
        );
        assert!(
            removed["removed"].as_array().is_some_and(|r| !r.is_empty()),
            "{removed}"
        );
        let all: String = case.seed.iter().map(|(rel, _)| text(&sb, rel)).collect();
        assert!(
            all.contains(case.user_marker),
            "{}: user entry kept",
            case.agent
        );
        assert!(
            !text(&sb, case.pacer_marker.0).contains("--planner"),
            "{}: pacer's entries are gone",
            case.agent
        );
    }
}

/// 3: Claude Code connect runs only the MCP lookup and removal through the CLI, never the add.
#[test]
fn s4_4_3_claude_runs_only_the_mcp_lookup() {
    let sb = sandbox();
    write(&sb, ".claude/settings.json", "{\"theme\": \"dark\"}\n");
    let service = sb.serve();
    connect(&sb, &service, "claude-code");
    let calls = cli_calls(&sb);
    assert!(!calls.contains("mcp add"), "{calls}");
    assert!(
        calls
            .lines()
            .all(|l| l == "claude mcp get pacer" || l == "claude mcp remove -s user pacer"),
        "{calls}"
    );
    assert!(text(&sb, ".claude/settings.json").contains("\"statusLine\""));
    assert!(text(&sb, ".claude/skills/pacer/SKILL.md").len() > 100);
}

/// 4: a strategy account folder is the target: files go under the account's home, the real default
/// folder is untouched, and undo restores them.
#[test]
fn s4_4_4_a_strategy_account_folder_is_the_target() {
    let mut sb = sandbox();
    let home = sb.home().to_string_lossy().into_owned();
    fs::write(
        sb.pacer_home().join("strategy.yaml"),
        format!(
            "planner: codex#work\naccounts:\n  work:\n    kind: codex\n    home: {home}/work-codex\nrunners:\n  codex#work: {{}}\n"
        ),
    )
    .unwrap_or_else(|e| panic!("{e}"));
    write(&sb, "work-codex/config.toml", "model = \"mine\"\n");
    let service = sb.serve();
    let done = connect(&sb, &service, "codex");
    assert_eq!(done["undo"]["available"], true, "{done}");
    assert!(sb.home().join("work-codex/skills/pacer/SKILL.md").exists());
    assert!(
        !sb.home().join(".codex").exists(),
        "the default folder is untouched"
    );
    let manifest =
        fs::read_to_string(sb.pacer_home().join("install-manifest.json")).unwrap_or_default();
    assert!(manifest.contains("codex#work"), "{manifest}");
    let undone = ok(
        &sb,
        &service,
        "agent.undo",
        json!({"agent": "codex", "consent": true, "preview_revision": done["undo"]["revision"]}),
    );
    assert!(
        undone["removed"].as_array().is_some_and(|r| !r.is_empty()),
        "{undone}"
    );
    assert!(!sb.home().join("work-codex/skills/pacer/SKILL.md").exists());
    assert_eq!(text(&sb, "work-codex/config.toml"), "model = \"mine\"\n");
    // A loadable strategy makes the status timer try the plugin readers once (S1.5 removes this).
    assert!(
        sb.wait_until(std::time::Duration::from_secs(90), || !sb
            .core_skips()
            .is_empty()),
        "the status timer's first refresh did not run"
    );
    sb.allow_core_reach("plugin core link");
}

/// 5: a malformed Claude settings.json is reported at preview, connect refuses, nothing is written.
#[test]
fn s4_4_5_malformed_settings_refuse_and_write_nothing() {
    let sb = sandbox();
    write(&sb, ".claude/settings.json", "{ not json");
    let service = sb.serve();
    let preview = ok(
        &sb,
        &service,
        "agent.preview",
        json!({"agent": "claude-code"}),
    );
    assert!(
        preview["detail"]
            .as_str()
            .unwrap_or_default()
            .contains("malformed settings"),
        "{preview}"
    );
    let reply = sb.http(
        &service,
        "agent.connect",
        json!({"agent": "claude-code", "consent": true, "preview_revision": preview["revision"]}),
    );
    let body = reply.json();
    assert!(reply.status >= 400, "{body}");
    assert_eq!(text(&sb, ".claude/settings.json"), "{ not json");
    assert!(!sb.home().join(".claude/skills/pacer/SKILL.md").exists());
    assert!(!sb.pacer_home().join("install-manifest.json").exists());
}
