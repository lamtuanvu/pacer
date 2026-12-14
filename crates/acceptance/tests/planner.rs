#![allow(clippy::unwrap_used)]
//! S5.11: `strategy.build` opens the planner terminal natively, with the core off.
//!
//! No terminal app, tmux or agent ever runs: the configured `terminal.open` template names a
//! recording stub first on `PATH` that only copies the launch script it is handed, and every
//! agent on `PATH` is an inert stub. The service runs under a temp `HOME` and `PACER_HOME`
//! with `PACER_LOGIN_ENV=off`, and is killed when its guard drops.
use pacer_acceptance::{Opts, Sandbox, Service};
use serde_json::{Value, json};
use std::{fs, os::unix::fs::PermissionsExt, path::Path};

const STRATEGY: &str = "planner: claude-code\naccounts:\n  claude: {kind: claude}\n";
const RID: &str = "00000000-0000-4000-8000-0000000000a1";

/// Every spelling of a permission-skipping start-up flag (blocker B9).
const FORBIDDEN: &[&str] = &[
    "--dangerously-skip-permissions",
    "--dangerously-bypass-approvals-and-sandbox",
    "--yolo",
    "--auto",
    "--always-approve",
    "--force",
    "--trust",
    "--sandbox",
    "--full-auto",
    "bypass",
];

fn script(path: &Path, body: &str) {
    fs::write(path, format!("#!/bin/sh\n{body}")).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

fn root(sb: &Sandbox) -> std::path::PathBuf {
    sb.home().parent().unwrap().to_path_buf()
}

/// A core-off sandbox with inert agents and a recording terminal opener (`with_opener`).
fn sandbox(with_opener: bool) -> Sandbox {
    let mut sb = Sandbox::new(Opts::core_off());
    sb.set_env("PACER_LOGIN_ENV", "off");
    sb.set_env("DISPLAY", ":99");
    let stubs = root(&sb).join("stubs");
    fs::create_dir_all(&stubs).unwrap();
    for agent in ["claude", "codex", "opencode"] {
        script(&stubs.join(agent), "exit 97\n");
    }
    script(&stubs.join("cursor-agent"), "echo 2026.01.02-abcdef1\n");
    // Neither a macOS `open` nor tmux nor a Linux terminal may start anything real.
    for name in ["open", "osascript", "tmux", "x-terminal-emulator"] {
        script(&stubs.join(name), "exit 97\n");
    }
    script(
        &stubs.join("recorder"),
        &format!(
            "n=$(ls '{dir}' | wc -l | tr -d ' ')\n/bin/cat \"$1\" > '{dir}'/launch.$n\n",
            dir = root(&sb).join("launches").display()
        ),
    );
    fs::create_dir_all(root(&sb).join("launches")).unwrap();
    fs::create_dir_all(sb.pacer_home()).unwrap();
    let terminal = if with_opener {
        "terminal:\n  open: \"recorder {cmd}\"\n"
    } else {
        ""
    };
    fs::write(
        sb.pacer_home().join("strategy.yaml"),
        format!("{STRATEGY}{terminal}"),
    )
    .unwrap();
    sb
}

fn call(sb: &Sandbox, service: &Service, params: Value) -> Value {
    sb.http(service, "strategy.build", params).json()
}

fn result(sb: &Sandbox, service: &Service, params: Value) -> Value {
    let body = call(sb, service, params);
    assert!(body.get("error").is_none(), "{body}");
    body["result"].clone()
}

fn launches(sb: &Sandbox) -> Vec<String> {
    let mut files: Vec<_> = fs::read_dir(root(sb).join("launches"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    files.sort();
    files
        .iter()
        .map(|p| fs::read_to_string(p).unwrap())
        .collect()
}

fn no_skipping(launch: &str) {
    for flag in FORBIDDEN {
        assert!(!launch.contains(flag), "{flag} in {launch}");
    }
}

fn prompt_files(sb: &Sandbox) -> Vec<String> {
    let dir = sb.pacer_home().join("link").join("sessions");
    fs::read_dir(dir)
        .map(|entries| {
            entries
                .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default()
}

/// With the core off: the prompt carries the natively rendered live status, the planner opens
/// in the configured terminal under the agent's normal permissions, and no core is reached.
#[test]
fn a_planner_terminal_opens_natively_with_normal_permissions() {
    let sb = sandbox(true);
    let service = sb.serve();
    let out = result(
        &sb,
        &service,
        json!({"agent": "claude-code", "brief": "Reserve more for planning"}),
    );
    assert_eq!(out["opened"], true, "{out}");
    assert_eq!(out["target"], "terminal", "{out}");
    let command = out["command"].as_str().unwrap();
    assert!(command.starts_with("claude --"), "{command}");
    assert!(out.get("terminalId").is_none(), "{out}");
    let all = launches(&sb);
    assert_eq!(all.len(), 1, "{all:?}");
    no_skipping(&all[0]);
    assert!(all[0].contains("claude"), "{}", all[0]);
    assert!(all[0].contains("Reserve more for planning"), "{}", all[0]);
    let files = prompt_files(&sb);
    let md = files.iter().find(|f| f.ends_with(".md")).unwrap();
    let prompt = fs::read_to_string(sb.pacer_home().join("link/sessions").join(md)).unwrap();
    assert!(
        prompt.starts_with(
            "# Build a pacer strategy\n\nReserve more for planning\n\nBase: default\n"
        ),
        "{prompt}"
    );
    assert!(prompt.contains("Current status:\n"), "{prompt}");
    assert!(prompt.contains("\npolicy: open\n"), "{prompt}");
    assert!(prompt.contains("\nMode: "), "{prompt}");
    assert!(prompt.contains("\nPace clock: "), "{prompt}");
    assert!(
        prompt.contains("who: claude-code. Never switch strategies.\n"),
        "{prompt}"
    );
    assert!(!sb.marker_present(), "a core was reached");
}

/// Every supported planner starts with its own normal prompt.
#[test]
fn no_supported_planner_gets_a_permission_skipping_flag() {
    let sb = sandbox(true);
    let service = sb.serve();
    for agent in ["claude-code", "codex", "cursor", "opencode"] {
        let out = result(&sb, &service, json!({"agent": agent, "brief": "Plan"}));
        assert_eq!(out["opened"], true, "{agent}: {out}");
        no_skipping(out["command"].as_str().unwrap());
    }
    let all = launches(&sb);
    assert_eq!(all.len(), 4, "{all:?}");
    for launch in &all {
        no_skipping(launch);
    }
    assert!(all[1].contains("codex"), "{}", all[1]);
    assert!(all[3].contains("opencode"), "{}", all[3]);
}

/// A repeated request ID reuses the stored prompt and still opens; changed details are refused.
#[test]
fn a_request_id_is_idempotent_and_detail_bound() {
    let sb = sandbox(true);
    let service = sb.serve();
    let params = json!({"agent": "codex", "brief": "Same", "request_id": RID});
    let first = result(&sb, &service, params.clone());
    let again = result(&sb, &service, params);
    assert_eq!(first["opened"], true);
    assert_eq!(again["opened"], true);
    let files = prompt_files(&sb);
    assert_eq!(
        files.iter().filter(|f| f.ends_with(".md")).count(),
        1,
        "{files:?}"
    );
    let changed = call(
        &sb,
        &service,
        json!({"agent": "codex", "brief": "Different", "request_id": RID}),
    );
    assert_eq!(changed["error"]["code"], "invalid_input", "{changed}");
    assert_eq!(
        changed["error"]["message"],
        "strategy request ID was used with different details"
    );
}

/// Bad input keeps the TypeScript wire errors; a host with no terminal gets the command to run.
#[test]
fn errors_and_a_headless_host_keep_their_shapes() {
    let sb = sandbox(false);
    let service = sb.serve();
    let bad = call(&sb, &service, json!({"agent": "grok"}));
    assert_eq!(bad["error"]["code"], "invalid_input", "{bad}");
    assert!(
        bad["error"]["message"]
            .as_str()
            .unwrap()
            .starts_with("agent: Invalid option"),
        "{bad}"
    );
    let unknown = call(&sb, &service, json!({"from": "nope"}));
    assert_eq!(unknown["error"]["code"], "invalid_input", "{unknown}");
    assert_eq!(unknown["error"]["message"], "unknown strategy \"nope\"");
    let out = result(&sb, &service, json!({"brief": "Plan"}));
    assert_eq!(out["opened"], false, "{out}");
    assert_eq!(out["target"], "none", "{out}");
    let command = out["command"].as_str().unwrap();
    assert!(command.starts_with("claude --"), "{command}");
    no_skipping(command);
    assert!(launches(&sb).is_empty());
}
