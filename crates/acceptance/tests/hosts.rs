#![allow(clippy::unwrap_used)]
//! S5.10: core off, stub SSH only, disposable homes and process drop guards.
use pacer_acceptance::{Opts, Sandbox, Service};
use serde_json::{Value, json};
use std::fs;

const STRATEGY: &str = "planner: claude-code\naccounts:\n  claude: {kind: claude}\n  codex: {kind: codex}\nrunners:\n  codex: {}\nrouting:\n  - default: [codex]\n";
struct HostSandbox(Sandbox);
impl std::ops::Deref for HostSandbox {
    type Target = Sandbox;
    fn deref(&self) -> &Sandbox {
        &self.0
    }
}
impl Drop for HostSandbox {
    fn drop(&mut self) {
        use sha2::{Digest, Sha256};
        use std::os::unix::fs::MetadataExt;
        let home = self.pacer_home();
        let socket = home.join("ssh").join(format!("cm-{}", "f".repeat(40)));
        if socket.as_os_str().len() >= 104
            && let Ok(meta) = fs::metadata(&home)
        {
            let hash = hex::encode(Sha256::digest(home.as_os_str().as_encoded_bytes()));
            // Only this sandbox's derived directory, after its service drop guard ran.
            let _ = fs::remove_dir_all(format!("/tmp/pacer-ssh-{}-{}", meta.uid(), &hash[..16]));
        }
    }
}
fn off() -> HostSandbox {
    let sb = Sandbox::new(Opts {
        strategy_yaml: Some(STRATEGY.into()),
        ..Opts::core_off()
    });
    for name in [
        "ssh",
        "claude",
        "codex",
        "opencode",
        "grok",
        "cursor",
        "cursor-agent",
        "gemini",
        "agy",
        "launchctl",
        "systemctl",
        "security",
        "open",
        "tmux",
        "orca",
        "x-terminal-emulator",
    ] {
        sb.stub_script(name, "#!/bin/sh\nexit 127\n");
    }
    HostSandbox(sb)
}
fn ok(sb: &Sandbox, service: &Service, op: &str, p: Value) -> Value {
    let reply = sb.http(service, op, p);
    assert_eq!(reply.status, 200, "{op}: {}", reply.body);
    reply.json()["result"].clone()
}
#[test]
fn native_reads_and_strategy_edits_on_both_doors() {
    let sb = off();
    let service = sb.serve();
    assert_eq!(ok(&sb, &service, "host.list", json!({})), json!([]));
    ok(
        &sb,
        &service,
        "host.add",
        json!({"alias":"box","ssh":"box"}),
    );
    assert_eq!(
        ok(&sb, &service, "host.list", json!({}))[0]["state"],
        "ready"
    );
    let set = ok(
        &sb,
        &service,
        "host.set",
        json!({"alias":"box","paused":true,"max_tasks":3}),
    );
    assert_eq!(set["state"], "paused");
    assert_eq!(set["maxTasks"], 3);
    ok(
        &sb,
        &service,
        "host.repo.map",
        json!({"alias":"box","key":"github.com/acme/app","path":"~/app"}),
    );
    ok(
        &sb,
        &service,
        "host.account.add",
        json!({"alias":"box","account":"codex","home":"~/.codex"}),
    );
    let detail = ok(&sb, &service, "host.get", json!({"alias":"box"}));
    assert_eq!(detail["repos"][0]["origin"], "unknown");
    assert_eq!(detail["accounts"][0]["signedIn"], Value::Null);
    let mut rpc = sb.stdio();
    rpc.call("hello", json!({"protocol":3}));
    let result = rpc.call("host.list", json!({}));
    assert_eq!(result["result"][0]["alias"], "box", "{result}");
    let updated = rpc.call("host.set", json!({"alias":"box","paused":false}));
    assert_eq!(updated["result"]["paused"], false, "{updated}");
    let detail = rpc.call("host.get", json!({"alias":"box"}));
    assert_eq!(detail["result"]["alias"], "box", "{detail}");
    let check = rpc.call("host.check", json!({"alias":"box"}));
    assert_eq!(check["result"]["job"]["state"], "failed", "{check}");
    assert_eq!(rpc.finish(), Some(0));
    ok(&sb, &service, "host.remove", json!({"alias":"box"}));
}
#[test]
fn bad_alias_and_referenced_host_are_refused_without_ssh() {
    let sb = off();
    let service = sb.serve();
    let bad = sb.http(&service, "host.add", json!({"alias":"box;id","ssh":"box"}));
    assert_eq!(bad.json()["error"]["code"], "invalid_input");
    ok(
        &sb,
        &service,
        "host.add",
        json!({"alias":"box","ssh":"box"}),
    );
    let path = sb.pacer_home().join("strategy.yaml");
    let s = STRATEGY.replace("codex: {}", "codex@box: {}") + "hosts:\n  box: {ssh: box}\n";
    fs::write(path, s).unwrap();
    let bad = sb.http(&service, "host.remove", json!({"alias":"box"}));
    assert_eq!(bad.json()["error"]["code"], "conflict", "{}", bad.body);
    assert!(bad.body.contains("codex"));
}

const SSH: &str = r#"#!/bin/sh
d=$(dirname "$0")
for a in "$@"; do printf '%s\0' "$a" >> "$d/call-$$"; done
IFS= read -r input
printf '%s\n' "$input" > "$d/input-$$"
[ ! -f "$d/unreachable" ] || exit 255
[ ! -f "$d/slow" ] || sleep 1
for last; do :; done
encoded=$(printf '%s' "$last" | sed 's/.*printf %s \([A-Za-z0-9+/=]*\) |.*/\1/')
program=$(printf '%s' "$encoded" | base64 -d)
args=$(printf '%s' "$input" | base64 -d)
printf '__PACER_BEGIN__\n'
case "$program" in
  *'glibc='*) printf 'os=Linux\narch=x86_64\nglibc=2.35\ngit=git version 2.43.0\nsetsid=/usr/bin/setsid\nscript=script from util-linux 2.39\ntail=/usr/bin/tail\ncodex=/usr/bin/codex\n' ;;
  *'exists=1'*) printf 'exists=1\ngit=1\norigin=https://example.invalid/acme/app.git\nname=Acceptance\nemail=acceptance@example.invalid\n' ;;
esac
nonce=$(printf '%s' "$program" | sed -n 's/.*__PACER_DONE__=\([a-f0-9-]*\).*/\1/p')
[ -z "$nonce" ] || printf '\n__PACER_DONE__=%s\n' "$nonce"
"#;
fn calls(sb: &Sandbox) -> Vec<Vec<String>> {
    fs::read_dir(sb.stubs_dir())
        .unwrap()
        .flatten()
        .filter(|f| f.file_name().to_string_lossy().starts_with("call-"))
        .map(|f| {
            fs::read(f.path())
                .unwrap()
                .split(|c| *c == 0)
                .filter(|s| !s.is_empty())
                .map(|s| String::from_utf8_lossy(s).into_owned())
                .collect()
        })
        .collect()
}
#[test]
fn check_reports_every_probe_and_sends_user_values_only_on_stdin() {
    let sb = off();
    sb.stub_script("ssh", SSH);
    let service = sb.serve();
    ok(
        &sb,
        &service,
        "host.add",
        json!({"alias":"box","ssh":"box"}),
    );
    ok(
        &sb,
        &service,
        "host.repo.map",
        json!({"alias":"box","key":"example.invalid/acme/app","path":"~/user's $(touch hostile) repo"}),
    );
    let job = ok(&sb, &service, "host.check", json!({"alias":"box"}));
    settled(&sb, &service, &job);
    let report = ok(&sb, &service, "host.get", json!({"alias":"box"}));
    assert!(
        report["checks"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["name"] == "ssh" && c["ok"] == true),
        "{report}"
    );
    let calls = calls(&sb);
    assert_eq!(calls.len(), 2);
    for argv in calls {
        assert_eq!(
            &argv[..4],
            ["-o", "BatchMode=yes", "-o", "ConnectTimeout=10"]
        );
        assert_eq!(&argv[argv.len() - 3..argv.len() - 1], ["--", "box"]);
        assert!(
            argv.iter()
                .all(|a| !a.contains("hostile") && !a.contains("user's"))
        );
    }
    let detail = ok(&sb, &service, "host.get", json!({"alias":"box"}));
    assert!(detail["checkedAt"].is_number());
    assert_eq!(detail["repos"][0]["origin"], "matches");
}
#[test]
fn unreachable_skips_remaining_checks() {
    let sb = off();
    sb.stub_script("ssh", SSH);
    fs::write(sb.stubs_dir().join("unreachable"), "").unwrap();
    let service = sb.serve();
    ok(
        &sb,
        &service,
        "host.add",
        json!({"alias":"box","ssh":"box"}),
    );
    let job = ok(&sb, &service, "host.check", json!({"alias":"box"}));
    settled(&sb, &service, &job);
    let report = ok(&sb, &service, "host.get", json!({"alias":"box"}));
    assert_eq!(report["checks"][0]["ok"], false);
    assert_eq!(report["checks"][0]["detail"], "unreachable");
    assert!(
        report["checks"].as_array().unwrap()[1..]
            .iter()
            .all(|c| c["detail"] == "skipped")
    );
    assert_eq!(calls(&sb).len(), 1);
}
#[test]
fn setup_preflight_refusals_and_headless_terminal_make_no_ssh_call() {
    let sb = off();
    sb.stub_script("ssh", SSH);
    for name in ["open", "tmux", "orca", "x-terminal-emulator"] {
        sb.stub_script(name, "#!/bin/sh\nexit 127\n");
    }
    let service = sb.serve();
    ok(
        &sb,
        &service,
        "host.add",
        json!({"alias":"box","ssh":"box"}),
    );
    let bad = sb.http(
        &service,
        "host.repo.setup",
        json!({"alias":"box","key":"example.invalid/acme/app"}),
    );
    assert_eq!(bad.json()["error"]["code"], "invalid_input");
    let bad = sb.http(
        &service,
        "host.repo.setup",
        json!({"alias":"box","key":"example.invalid/acme/app","consent":true}),
    );
    assert!(bad.body.contains("repo not mapped"));
    let result = ok(&sb, &service, "host.terminal", json!({"alias":"box"}));
    assert_eq!(result["opened"], false, "{result}");
    assert_eq!(result["command"], "ssh box");
    assert!(calls(&sb).is_empty());
}
fn git(sb: &Sandbox, args: &[&str]) -> String {
    let out = sb.run_on_path("git", args);
    assert_eq!(out.code, 0, "{}", out.stderr);
    out.stdout.trim().into()
}
#[test]
fn missing_local_identity_is_refused_before_any_ssh() {
    let sb = off();
    sb.stub_script("ssh", SSH);
    git(
        &sb,
        &[
            "remote",
            "set-url",
            "origin",
            "https://example.invalid/acme/app.git",
        ],
    );
    git(&sb, &["config", "--local", "user.name", ""]);
    let service = sb.serve();
    ok(
        &sb,
        &service,
        "host.add",
        json!({"alias":"box","ssh":"box"}),
    );
    ok(
        &sb,
        &service,
        "host.repo.map",
        json!({"alias":"box","key":"example.invalid/acme/app","path":"~/app"}),
    );
    let bad = sb.http(
        &service,
        "host.repo.setup",
        json!({"alias":"box","key":"example.invalid/acme/app","consent":true}),
    );
    assert_eq!(bad.json()["error"]["code"], "invalid_input", "{}", bad.body);
    assert!(
        bad.body
            .contains("local repo needs user.name and user.email"),
        "{}",
        bad.body
    );
    assert!(calls(&sb).is_empty());
}
#[test]
fn cleanup_preserves_untransferred_results_and_dry_run_writes_nothing_remote() {
    let sb = off();
    sb.stub_script("ssh", SSH);
    git(
        &sb,
        &[
            "remote",
            "set-url",
            "origin",
            "https://example.invalid/acme/app.git",
        ],
    );
    let head = git(&sb, &["rev-parse", "HEAD"]);
    let a = "t-20261214-010101-aaaa";
    let b = "t-20261214-010102-bbbb";
    let c = "t-20261214-010103-cccc";
    git(&sb, &["branch", &format!("pacer/{a}")]);
    git(&sb, &["branch", &format!("pacer/{c}")]);
    let mut store = pacer_store::TaskStore::open(sb.pacer_home()).unwrap();
    for (id, received) in [(a, true), (b, false), (c, true)] {
        store.insert(&json!({"id":id,"rev":1,"state":"done","createdAt":100,"attempts":[],"brief":{"repo":sb.repo()},"review":{"accepted":true},
            "run":{"host":"box","mode":"new","remoteWorktree":if id == c {"/tmp/unrelated-checkout".into()} else {format!("/tmp/home/.pacer-remote/worktrees/repo/{id}-1")},"attempt":1,"remoteDir":format!("/tmp/home/.pacer-remote/runs/{id}/1"),"transferredHead":if received {json!(head)}else{Value::Null}}}),100.0).unwrap();
    }
    drop(store);
    let service = sb.serve();
    ok(
        &sb,
        &service,
        "host.add",
        json!({"alias":"box","ssh":"box"}),
    );
    ok(
        &sb,
        &service,
        "host.repo.map",
        json!({"alias":"box","key":"example.invalid/acme/app","path":"~/app"}),
    );
    let preview = ok(
        &sb,
        &service,
        "host.clean",
        json!({"alias":"box","dry_run":true}),
    );
    let rows = preview["worktrees"].as_array().unwrap();
    assert_eq!(
        rows.iter().filter(|r| r["fate"] == "will remove").count(),
        2,
        "{preview}"
    );
    assert_eq!(rows.iter().filter(|r| r["fate"] == "kept").count(), 1);
    assert!(calls(&sb).is_empty());
    let job = ok(&sb, &service, "host.clean", json!({"alias":"box"}));
    let result = settled(&sb, &service, &job);
    assert_eq!(result["state"], "failed", "{result}");
    assert_eq!(calls(&sb).len(), 1);
}

fn settled(sb: &Sandbox, service: &Service, initial: &Value) -> Value {
    let id = initial["job"]["id"].as_str().unwrap();
    let mut last = Value::Null;
    assert!(
        sb.wait_until(std::time::Duration::from_secs(15), || {
            last = ok(sb, service, "job.get", json!({"id":id}));
            last["state"] != "running"
        }),
        "job did not settle: {last}"
    );
    last
}

#[test]
fn setup_runs_named_job_steps_with_completion_markers() {
    let sb = off();
    sb.stub_script("ssh", SSH);
    git(
        &sb,
        &[
            "remote",
            "set-url",
            "origin",
            "https://example.invalid/acme/app.git",
        ],
    );
    git(&sb, &["config", "--local", "user.name", "Acceptance"]);
    git(
        &sb,
        &[
            "config",
            "--local",
            "user.email",
            "acceptance@example.invalid",
        ],
    );
    let service = sb.serve();
    ok(
        &sb,
        &service,
        "host.add",
        json!({"alias":"box","ssh":"box"}),
    );
    ok(
        &sb,
        &service,
        "host.repo.map",
        json!({"alias":"box","key":"example.invalid/acme/app","path":"~/app"}),
    );
    let job = ok(
        &sb,
        &service,
        "host.repo.setup",
        json!({"alias":"box","key":"example.invalid/acme/app","consent":true}),
    );
    let result = settled(&sb, &service, &job);
    assert_eq!(result["state"], "passed", "{result}");
    assert_eq!(result["steps"][0]["state"], "skipped");
    assert_eq!(result["steps"][1]["state"], "passed");
    assert_eq!(result["steps"][2]["state"], "passed");
    assert!(calls(&sb).len() >= 4);
}
#[test]
fn check_jobs_deduplicate_and_leave_the_api_responsive() {
    let sb = off();
    sb.stub_script("ssh", SSH);
    fs::write(sb.stubs_dir().join("slow"), "").unwrap();
    let service = sb.serve();
    ok(
        &sb,
        &service,
        "host.add",
        json!({"alias":"box","ssh":"box"}),
    );
    let first = ok(&sb, &service, "host.check", json!({"alias":"box"}));
    let second = ok(&sb, &service, "host.check", json!({"alias":"box"}));
    assert_eq!(first["job"]["id"], second["job"]["id"]);
    assert_eq!(
        ok(&sb, &service, "host.list", json!({}))[0]["state"],
        "checking"
    );
    let result = settled(&sb, &service, &first);
    assert_eq!(result["state"], "passed", "{result}");
    assert!(
        result["steps"]
            .as_array()
            .unwrap()
            .iter()
            .all(|s| s["state"] == "passed")
    );
    assert_eq!(calls(&sb).len(), 1);
}
#[test]
fn suggestions_parse_words_and_includes_without_executing_them() {
    let sb = off();
    let ssh = sb.home().join(".ssh");
    fs::create_dir_all(&ssh).unwrap();
    fs::write(
        ssh.join("config"),
        "Host used \"spare\" gpu-* !bad # comment\n HostName 192.0.2.1\nInclude hosts.conf\n",
    )
    .unwrap();
    fs::write(
        ssh.join("hosts.conf"),
        "Host included\n HostName example.invalid\n",
    )
    .unwrap();
    let service = sb.serve();
    ok(
        &sb,
        &service,
        "host.add",
        json!({"alias":"box","ssh":"used"}),
    );
    assert_eq!(
        ok(&sb, &service, "host.suggest", json!({})),
        json!(["spare", "included"])
    );
    assert!(calls(&sb).is_empty());
}
#[cfg(feature = "test-seams")]
#[test]
fn stored_check_time_uses_the_injected_clock() {
    let sb = off();
    sb.stub_script("ssh", SSH);
    let service = sb.serve();
    ok(
        &sb,
        &service,
        "host.add",
        json!({"alias":"box","ssh":"box"}),
    );
    let first = ok(&sb, &service, "host.check", json!({"alias":"box"}));
    settled(&sb, &service, &first);
    let before = ok(&sb, &service, "host.get", json!({"alias":"box"}))["checkedAt"]
        .as_f64()
        .unwrap();
    sb.advance_clock(3600.0);
    let next = ok(&sb, &service, "host.check", json!({"alias":"box"}));
    settled(&sb, &service, &next);
    let after = ok(&sb, &service, "host.get", json!({"alias":"box"}))["checkedAt"]
        .as_f64()
        .unwrap();
    assert!(after - before >= 3600.0, "{before} {after}");
}
#[test]
fn missing_completion_nonce_fails_the_identity_step() {
    let sb = off();
    sb.stub_script(
        "ssh",
        &SSH.replace(
            "[ -z \"$nonce\" ] || printf",
            "[ -z \"$nonce\" ] || [ -f \"$d/drop-nonce\" ] || printf",
        ),
    );
    fs::write(sb.stubs_dir().join("drop-nonce"), "").unwrap();
    git(
        &sb,
        &[
            "remote",
            "set-url",
            "origin",
            "https://example.invalid/acme/app.git",
        ],
    );
    git(&sb, &["config", "--local", "user.name", "Acceptance"]);
    git(
        &sb,
        &[
            "config",
            "--local",
            "user.email",
            "acceptance@example.invalid",
        ],
    );
    let service = sb.serve();
    ok(
        &sb,
        &service,
        "host.add",
        json!({"alias":"box","ssh":"box"}),
    );
    ok(
        &sb,
        &service,
        "host.repo.map",
        json!({"alias":"box","key":"example.invalid/acme/app","path":"~/app"}),
    );
    let job = ok(
        &sb,
        &service,
        "host.repo.setup",
        json!({"alias":"box","key":"example.invalid/acme/app","consent":true}),
    );
    let result = settled(&sb, &service, &job);
    assert_eq!(result["state"], "failed", "{result}");
    assert_eq!(result["steps"][1]["state"], "failed");
}
#[test]
fn host_check_refreshes_passive_codex_usage_without_agents() {
    let sb = off();
    sb.stub_script("ssh", &SSH.replace("  *'glibc='*)", "  *'rate_limits'*) printf '%s\\n' '{\"timestamp\":100,\"payload\":{\"rate_limits\":{\"primary\":{\"used_percent\":25,\"window_minutes\":300,\"resets_at\":200}}}}' ;;\n  *'glibc='*)"));
    fs::write(
        sb.pacer_home().join("strategy.yaml"),
        STRATEGY.replace("codex: {}", "codex@box: {}") + "hosts:\n  box: {ssh: box}\n",
    )
    .unwrap();
    let service = sb.serve();
    let job = ok(&sb, &service, "host.check", json!({"alias":"box"}));
    assert_eq!(settled(&sb, &service, &job)["state"], "passed");
    // The probe files the host's reading in the usage ledger under that host's folder.
    let filed: Vec<Value> = fs::read_dir(sb.pacer_home().join("usage/codex"))
        .unwrap()
        .map(|e| serde_json::from_slice(&fs::read(e.unwrap().path()).unwrap()).unwrap())
        .collect();
    assert_eq!(filed.len(), 1, "{filed:?}");
    assert_eq!(filed[0]["schema"], 1);
    assert_eq!(filed[0]["windows"][0]["usedPct"], 25.0, "{filed:?}");
    assert!(!sb.pacer_home().join("cache/remote-usage").exists());
    assert_eq!(calls(&sb).len(), 2);
}
#[test]
fn setup_rechecks_the_mapping_captured_before_queuing() {
    let sb = off();
    sb.stub_script("ssh", SSH);
    fs::write(sb.stubs_dir().join("slow"), "").unwrap();
    git(
        &sb,
        &[
            "remote",
            "set-url",
            "origin",
            "https://example.invalid/acme/app.git",
        ],
    );
    git(&sb, &["config", "--local", "user.name", "Acceptance"]);
    git(
        &sb,
        &[
            "config",
            "--local",
            "user.email",
            "acceptance@example.invalid",
        ],
    );
    let service = sb.serve();
    ok(
        &sb,
        &service,
        "host.add",
        json!({"alias":"box","ssh":"box"}),
    );
    ok(
        &sb,
        &service,
        "host.repo.map",
        json!({"alias":"box","key":"example.invalid/acme/app","path":"~/app"}),
    );
    let job = ok(
        &sb,
        &service,
        "host.repo.setup",
        json!({"alias":"box","key":"example.invalid/acme/app","consent":true}),
    );
    assert!(sb.wait_until(std::time::Duration::from_secs(5), || !calls(&sb).is_empty()));
    ok(
        &sb,
        &service,
        "host.repo.map",
        json!({"alias":"box","key":"example.invalid/acme/app","path":"~/changed"}),
    );
    let result = settled(&sb, &service, &job);
    assert_eq!(result["state"], "failed", "{result}");
    assert!(
        result
            .to_string()
            .contains("configured clone changed after consent")
    );
    assert_eq!(calls(&sb).len(), 1);
}

#[test]
fn cleanup_refuses_another_attempt_branch_without_ssh() {
    let sb = off();
    sb.stub_script("ssh", SSH);
    git(
        &sb,
        &[
            "remote",
            "set-url",
            "origin",
            "https://example.invalid/acme/app.git",
        ],
    );
    let head = git(&sb, &["rev-parse", "HEAD"]);
    let id = "t-20261214-010104-dddd";
    git(&sb, &["branch", &format!("pacer/{id}")]);
    let mut store = pacer_store::TaskStore::open(sb.pacer_home()).unwrap();
    store.insert(&json!({"id":id,"rev":1,"state":"done","createdAt":100,"attempts":[],"brief":{"repo":sb.repo()},"review":{"accepted":true},
        "run":{"host":"box","mode":"new","remoteWorktree":format!("/tmp/home/.pacer-remote/worktrees/repo/{id}-1"),"attempt":1,"remoteDir":format!("/tmp/home/.pacer-remote/runs/{id}/1"),"remoteBranch":format!("pacer/{id}-2"),"transferredHead":head}}),100.0).unwrap();
    drop(store);
    let service = sb.serve();
    ok(
        &sb,
        &service,
        "host.add",
        json!({"alias":"box","ssh":"box"}),
    );
    ok(
        &sb,
        &service,
        "host.repo.map",
        json!({"alias":"box","key":"example.invalid/acme/app","path":"~/app"}),
    );
    let job = ok(&sb, &service, "host.clean", json!({"alias":"box"}));
    assert_eq!(settled(&sb, &service, &job)["state"], "failed");
    assert!(calls(&sb).is_empty());
}

#[test]
fn work_grant_host_effects_refuse_natively_with_core_off() {
    let mut sb = off();
    sb.stub_script("ssh", SSH);
    let mut service = sb.serve();
    // Owner request is allowed on the native path; a work grant must never borrow it.
    ok(
        &sb,
        &service,
        "host.add",
        json!({"alias":"box","ssh":"box"}),
    );
    let job = ok(&sb, &service, "host.check", json!({"alias":"box"}));
    assert_eq!(settled(&sb, &service, &job)["state"], "passed");
    let before = calls(&sb).len();
    let (id, token) = live_work_grant(&sb);
    // Public HTTP bearer gate and scoped stdio must both answer with no Core child.
    for grant in [&token, &format!("pwg_{}", "b".repeat(64))] {
        service.token = grant.clone();
        for op in [
            "host.check",
            "host.repo.setup",
            "host.clean",
            "host.terminal",
        ] {
            let response = sb.http(
                &service,
                op,
                json!({"alias":"box","consent":true,"key":"example.invalid/acme/app"}),
            );
            assert_eq!(
                response.json()["error"]["code"],
                "not_allowed",
                "{}",
                response.body
            );
            let message = if grant == &token {
                "Operation is not allowed by this work grant"
            } else {
                "Expired or revoked work grant"
            };
            assert_eq!(
                response.json()["error"]["message"],
                message,
                "{}",
                response.body
            );
        }
    }
    sb.0.set_env("PACER_WORK_GRANT", &token);
    sb.0.set_env("PACER_TASK_ID", id);
    let mut rpc = sb.stdio();
    let hello = rpc.call("hello", json!({"protocol":3}));
    assert!(hello.get("result").is_some(), "{hello}");
    for op in [
        "host.check",
        "host.repo.setup",
        "host.clean",
        "host.terminal",
    ] {
        let result = rpc.call(op, json!({"alias":"box"}));
        assert!(
            result
                .to_string()
                .contains("Operation is not allowed by this work grant"),
            "{result}"
        );
    }
    assert_eq!(rpc.finish(), Some(0));
    assert_eq!(calls(&sb).len(), before);
}

fn live_work_grant(sb: &Sandbox) -> (&'static str, String) {
    use sha2::{Digest, Sha256};
    let id = "t-20261214-010105-eeee";
    let token = format!("pwg_{}", "a".repeat(64));
    {
        let mut store = pacer_store::TaskStore::open(sb.pacer_home()).unwrap();
        store.insert(&json!({"id":id,"rev":1,"state":"running","createdAt":100,"attempts":[],"brief":{"repo":sb.repo()}}),100.0).unwrap();
        store
            .connection()
            .unwrap()
            .execute_batch(include_str!("../../lifecycle/src/work.sql"))
            .unwrap();
        store
            .connection()
            .unwrap()
            .execute(
                "INSERT INTO work_nodes(task_id,root_id,depth,options) VALUES(?1,?1,0,'{}')",
                [id],
            )
            .unwrap();
        store.connection().unwrap().execute("INSERT INTO work_grants(hash,task_id,attempt,expires,revoked,kind) VALUES(?1,?2,1,9999999999,0,'work')",[hex::encode(Sha256::digest(token.as_bytes())),id.into()]).unwrap();
    }
    (id, token)
}

/// Refusals precede numeric-id forwarding, both at the off sink and with a recording Core.
#[test]
fn work_grant_host_numeric_ids_never_reach_core() {
    use std::time::Duration;
    for core_on in [false, true] {
        let mut sb = off();
        if core_on {
            sb.0.set_env("PACER_CORE", "on");
            sb.stub_script(
                "record-core",
                r#"#!/bin/sh
if [ "$1" = --pacer-component-descriptor ]; then
    printf '{"schemaVersion":1}\n'
    exit 0
fi
while IFS= read -r line; do
    case "$line" in
        *'"id"'*) printf '%s\n' "$line" >> "$PACER_HOME/forwarded-requests" ;;
    esac
done
"#,
            );
            sb.0.set_env(
                "PACER_CORE_ARGV",
                &json!([sb.stubs_dir().join("record-core")]).to_string(),
            );
        }
        let (task, token) = live_work_grant(&sb);
        sb.0.set_env("PACER_WORK_GRANT", &token);
        sb.0.set_env("PACER_TASK_ID", task);
        let mut rpc = sb.stdio();
        assert!(
            rpc.call("hello", json!({"protocol":3}))
                .get("result")
                .is_some()
        );
        for method in ["host.check", "client.list", "desktop.capture.targets"] {
            let mut cases = vec![
                r#"{"nested":[{"alias":"\ud800"}]}"#.to_owned(),
                r#"{"alias":"box"}"#.to_owned(),
                r#"{"number":1e400}"#.to_owned(),
                r#"{"number":-1e400}"#.to_owned(),
            ];
            for depth in [513, 10_000] {
                for leaf in [r#""\ud800""#, "0"] {
                    cases.push(format!(
                        "{}{}{}",
                        "[".repeat(depth),
                        leaf,
                        "]".repeat(depth)
                    ));
                }
            }
            for params in cases {
                for (id, echoed) in [
                    ("1", "1"),
                    ("9007199254740992", "9007199254740992"),
                    ("1.5", "1.5"),
                    ("9007199254740993", "9007199254740992"),
                    ("-0", "0"),
                    (r#""\ufdd0""#, "\"\u{fdd0}\""),
                    (r#""café""#, r#""café""#),
                ] {
                    rpc.send_line(&format!(
                        r#"{{"params":{params},"jsonrpc":"2.0","id":{id},"method":"{method}"}}"#
                    ));
                    let wire = rpc
                        .read_line(Duration::from_secs(5))
                        .unwrap_or_else(|| panic!("native refusal within 5 s"));
                    let reply: Value = serde_json::from_str(&wire).unwrap();
                    assert_eq!(
                        reply["error"]["data"]["code"], "not_allowed",
                        "{method}: {wire}"
                    );
                    assert!(
                        wire.contains(&format!(r#""id":{echoed},"#)),
                        "JavaScript id echo: {wire}"
                    );
                    if method == "host.check" {
                        assert_eq!(
                            reply["error"]["message"],
                            "Operation is not allowed by this work grant",
                            "{wire}"
                        );
                    }
                }
            }
        }
        assert_eq!(rpc.finish(), Some(0));
        assert!(!sb.pacer_home().join("forwarded-requests").exists());
        assert!(!sb.marker_present());
        if core_on {
            // JavaScript-invalid envelopes retain the existing Core forwarding
            // path. These are separate from the zero-forward refusal session.
            let mut invalid = vec![
                r#"{"jsonrpc":"2.0","id":1,"method":"host.check","params":{"alias":"\ud800",}}"#.to_owned(),
                r#"{"jsonrpc":"2.0","id":1.5,"method":"client.list","params":{"alias":"\uZZZZ"}}"#.to_owned(),
                r#"{"jsonrpc":"2.0","id":9007199254740992,"method":"desktop.capture.targets","params":undefined}"#.to_owned(),
            ];
            for method in ["host.check", "client.list", "desktop.capture.targets"] {
                invalid.push(format!(
                    r#"{{"params":[{}"\ud800"{},],"id":1.5,"method":"{method}","jsonrpc":"2.0"}}"#,
                    "[".repeat(10_000),
                    "]".repeat(10_000)
                ));
            }
            let mut rpc = sb.stdio();
            assert!(
                rpc.call("hello", json!({"protocol":3}))
                    .get("result")
                    .is_some()
            );
            for line in &invalid {
                rpc.send_line(line);
            }
            assert_eq!(rpc.finish(), Some(0));
            let recorded =
                std::fs::read_to_string(sb.pacer_home().join("forwarded-requests")).unwrap();
            assert_eq!(recorded, format!("{}\n", invalid.join("\n")));
        }
    }
}

/// A mapped host whose local checkout matches it, with bundled plugin `plugin` switched off.
fn with_plugin_off(plugin: &str) -> (HostSandbox, Service) {
    let sb = off();
    sb.stub_script("ssh", SSH);
    git(
        &sb,
        &[
            "remote",
            "set-url",
            "origin",
            "https://example.invalid/acme/app.git",
        ],
    );
    git(&sb, &["config", "--local", "user.name", "Acceptance"]);
    git(
        &sb,
        &[
            "config",
            "--local",
            "user.email",
            "acceptance@example.invalid",
        ],
    );
    let service = sb.serve();
    ok(
        &sb,
        &service,
        "host.add",
        json!({"alias":"box","ssh":"box"}),
    );
    ok(
        &sb,
        &service,
        "host.repo.map",
        json!({"alias":"box","key":"example.invalid/acme/app","path":"~/app"}),
    );
    ok(&sb, &service, "plugin.disable", json!({"id": plugin}));
    (sb, service)
}

/// The settled setup job with `plugin` off, and how many times `ssh` ran.
fn setup_with_plugin_off(plugin: &str, extra: Value) -> (Value, usize) {
    let (sb, service) = with_plugin_off(plugin);
    let mut params = json!({"alias":"box","key":"example.invalid/acme/app","consent":true});
    params
        .as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    let job = ok(&sb, &service, "host.repo.setup", params);
    let job = settled(&sb, &service, &job);
    (job, calls(&sb).len())
}

/// `setup` (`src/remote/hosts.ts`): the checkout read goes through the host runner alone, the
/// identity step through the remote caller, which opens its session on the host runner.
#[test]
fn setup_runs_no_ssh_through_a_plugin_that_is_off() {
    for (plugin, extra, message, ssh) in [
        ("pacer-ssh", json!({}), "host box unreachable", 0),
        (
            "pacer-ssh",
            json!({"clone": false}),
            "one distinct SSH host runner provider is required",
            0,
        ),
        // The checkout read is the host runner's, which is on; nothing is changed on the host.
        (
            "pacer-remote-caller",
            json!({}),
            "bundled remote caller plugin is unavailable",
            1,
        ),
        (
            "pacer-remote-caller",
            json!({"clone": false}),
            "bundled remote caller plugin is unavailable",
            0,
        ),
    ] {
        let (job, count) = setup_with_plugin_off(plugin, extra.clone());
        assert_eq!(job["state"], "failed", "{plugin} {extra}: {job}");
        assert!(job.to_string().contains(message), "{plugin} {extra}: {job}");
        assert_eq!(count, ssh, "{plugin} {extra}: {job}");
    }
}

#[test]
fn clean_runs_no_ssh_and_keeps_the_task_while_pacer_ssh_is_off() {
    let (sb, service) = with_plugin_off("pacer-ssh");
    let head = git(&sb, &["rev-parse", "HEAD"]);
    let id = "t-20261214-010101-aaaa";
    git(&sb, &["branch", &format!("pacer/{id}")]);
    let mut store = pacer_store::TaskStore::open(sb.pacer_home()).unwrap();
    store
        .insert(
            &json!({"id":id,"rev":1,"state":"done","createdAt":100,"attempts":[],
                "brief":{"repo":sb.repo()},"review":{"accepted":true},
                "run":{"host":"box","mode":"new","attempt":1,"transferredHead":head,
                    "remoteWorktree":format!("/tmp/home/.pacer-remote/worktrees/repo/{id}-1"),
                    "remoteDir":format!("/tmp/home/.pacer-remote/runs/{id}/1")}}),
            100.0,
        )
        .unwrap();
    drop(store);
    let job = ok(&sb, &service, "host.clean", json!({"alias":"box"}));
    let job = settled(&sb, &service, &job);
    assert_eq!(job["state"], "failed", "{job}");
    assert!(
        job.to_string()
            .contains(&format!("{id}: remote cleanup failed")),
        "{job}"
    );
    assert_eq!(calls(&sb).len(), 0, "{job}");
    // Back on, the same clean reaches the host.
    ok(&sb, &service, "plugin.enable", json!({"id": "pacer-ssh"}));
    let job = ok(&sb, &service, "host.clean", json!({"alias":"box"}));
    settled(&sb, &service, &job);
    assert!(!calls(&sb).is_empty());
}
