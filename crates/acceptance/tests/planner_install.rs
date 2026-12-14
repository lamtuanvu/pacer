#![allow(clippy::unwrap_used, clippy::expect_used)]
//! S2.9 ownership: compiled-in planners answer over HTTP and stdio with either core mode.
use pacer_acceptance::{Opts, Recipe, Sandbox};
use serde_json::{Value, json};
use std::fs;

fn sandbox(core_on: bool) -> Sandbox {
    let mut sb = Sandbox::new(if core_on {
        Opts::core_on()
    } else {
        Opts::core_off()
    });
    for name in [
        "launchctl",
        "systemctl",
        "claude",
        "codex",
        "cursor",
        "cursor-agent",
        "opencode",
        "grok",
        "agent",
    ] {
        sb.stub(name, Recipe::Broken);
    }
    let stable = sb.home().join("pacer-stub");
    fs::write(&stable, "fixture").unwrap();
    sb.set_env("PACER_BIN", &stable.to_string_lossy());
    sb
}

const ORIGINAL: &str = "{\n  \"theme\": \"dark\", \"user\": true\n}\n";

fn exercise(mut call: impl FnMut(&str, Value) -> Value, sb: &Sandbox) {
    let path = sb.home().join(".claude/settings.json");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, ORIGINAL).unwrap();
    let preview = call("agent.preview", json!({"agent": "claude-code"}));
    assert!(preview["revision"].is_string(), "{preview}");
    let done = call(
        "agent.connect",
        json!({"agent": "claude-code", "consent": true, "preview_revision": preview["revision"]}),
    );
    assert_eq!(done["undo"]["available"], true, "{done}");
    let installed = fs::read_to_string(&path).unwrap();
    assert!(installed.contains("--planner claude-code"));
    let fresh = call("agent.preview", json!({"agent": "claude-code"}));
    fs::write(&path, format!("{installed}\n ")).unwrap();
    let stale = call(
        "agent.connect",
        json!({"agent": "claude-code", "consent": true, "preview_revision": fresh["revision"]}),
    );
    assert_eq!(stale["error"]["code"], "conflict", "{stale}");
    // Restore the exact installed bytes so the original undo is applicable.
    fs::write(&path, installed).unwrap();
    let undone = call(
        "agent.undo",
        json!({"agent": "claude-code", "consent": true, "preview_revision": done["undo"]["revision"]}),
    );
    assert!(undone["restored"].is_array(), "{undone}");
    assert_eq!(fs::read_to_string(path).unwrap(), ORIGINAL);
}

#[test]
fn compiled_in_planners_are_native_over_http_in_both_core_modes() {
    for core_on in [false, true] {
        let sb = sandbox(core_on);
        let service = sb.serve();
        exercise(
            |op, params| {
                let body = sb.http(&service, op, params).json();
                body.get("result").cloned().unwrap_or(body)
            },
            &sb,
        );
    }
}

#[test]
fn compiled_in_planners_are_native_over_stdio_in_both_core_modes() {
    for core_on in [false, true] {
        let sb = sandbox(core_on);
        let mut rpc = sb.stdio();
        rpc.call("hello", json!({"protocol": 3}));
        exercise(
            |op, params| {
                let mut body = rpc.call(op, params);
                if body["error"]["data"]["code"].is_string() {
                    body["error"]["code"] = body["error"]["data"]["code"].clone();
                }
                body.get("result").cloned().unwrap_or(body)
            },
            &sb,
        );
    }
}

#[test]
fn a_disabled_builtin_keeps_external_planner_selection_on_the_core() {
    let sb = sandbox(true);
    fs::write(
        sb.pacer_home().join("strategy.yaml"),
        "planner: codex\nplugins:\n  disabled: [pacer-planners]\n",
    )
    .unwrap();
    let service = sb.serve();
    assert!(
        sb.wait_until(std::time::Duration::from_secs(10), || {
            sb.http(&service, "agent.preview", json!({"agent":"codex"}))
                .json()["result"]["forwarded"]
                == true
        }),
        "the private Core bridge never became ready"
    );
    let mut rpc = sb.stdio();
    rpc.call("hello", json!({"protocol": 3}));
    let body = rpc.call("agent.preview", json!({"agent":"codex"}));
    assert_eq!(body["result"]["forwarded"], true, "{body}");
    assert!(!sb.home().join(".codex").exists());
}

#[test]
fn external_plugin_skills_keep_their_authoritative_core_path() {
    let sb = sandbox(true);
    fs::write(sb.pacer_home().join("strategy.yaml"),
        "planner: codex\nplugins:\n  installed:\n    fixture-skills:\n      version: 1.0.0\n      capabilities: []\n      agentSkills: [tool]\n").unwrap();
    let service = sb.serve();
    assert!(
        sb.wait_until(std::time::Duration::from_secs(10), || {
            sb.http(&service, "agent.preview", json!({"agent":"codex"}))
                .json()["result"]["forwarded"]
                == true
        }),
        "the private Core bridge never became ready"
    );
    assert!(!sb.home().join(".codex").exists());
}

/// A queued mutation must not stop this same connection from answering a read.
#[test]
fn stdio_preview_answers_while_connect_waits_for_install_lock() {
    use std::time::Duration;
    for core_on in [false, true] {
        let sb = sandbox(core_on);
        let mut rpc = sb.stdio();
        rpc.call("hello", json!({"protocol": 3}));
        let preview = rpc.call("agent.preview", json!({"agent":"claude-code"}));
        assert!(preview["result"]["revision"].is_string(), "{preview}");
        let dir = sb.pacer_home().join("install-locks");
        fs::create_dir_all(&dir).unwrap();
        // The test process is the live external holder; no helper process can leak on panic.
        let held = dir.join(format!("{}-held.json", std::process::id()));
        fs::write(
            &held,
            json!({"pid":std::process::id(),"ticket":1}).to_string(),
        )
        .unwrap();
        rpc.send_line(
            &json!({"jsonrpc":"2.0","id":"connect","method":"agent.connect",
            "params":{"agent":"claude-code","consent":true,
                "preview_revision":preview["result"]["revision"]}})
            .to_string(),
        );
        assert!(
            sb.wait_until(Duration::from_secs(5), || {
                fs::read_dir(&dir)
                    .unwrap()
                    .filter_map(Result::ok)
                    .any(|entry| {
                        entry.path() != held
                            && fs::read_to_string(entry.path())
                                .ok()
                                .and_then(|text| serde_json::from_str::<Value>(&text).ok())
                                .is_some_and(|value| value["ticket"].is_number())
                    })
            }),
            "connect never queued on the held lock"
        );
        rpc.send_line(
            &json!({"jsonrpc":"2.0","id":"preview","method":"agent.preview",
            "params":{"agent":"claude-code"}})
            .to_string(),
        );
        loop {
            let reply = rpc
                .read(Duration::from_secs(5))
                .expect("preview blocked behind connect");
            if reply.get("id").is_none() {
                continue;
            }
            assert_eq!(reply["id"], "preview", "{reply}");
            assert!(reply["result"]["revision"].is_string(), "{reply}");
            break;
        }
        fs::remove_file(&held).unwrap();
        loop {
            let reply = rpc
                .read(Duration::from_secs(10))
                .expect("connect did not finish after release");
            if reply.get("id").is_none() {
                continue;
            }
            assert_eq!(reply["id"], "connect", "{reply}");
            assert_eq!(reply["result"]["undo"]["available"], true, "{reply}");
            break;
        }
        assert_eq!(rpc.finish(), Some(0));
    }
}
