//! EXT1: with the TypeScript core off, an installed plugin that contributes `usage`, `notifier` and
//! `observation` is asked for each as TypeScript asks it (`src/plugins/usage-broker.ts`,
//! `src/notify/decide.ts`, `src/dispatch/plugin-adapters.ts`), next to the bundled ones. The plugin is a
//! `/bin/sh` driver that keeps every call. Sandbox homes and stub programs only.
#![allow(clippy::unwrap_used)]
use pacer_acceptance::{Opts, Sandbox, Service};
use serde_json::{Value, json};
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::PathBuf,
    time::{Duration, Instant},
};

const ID: &str = "fx-tools";
const DRIVER: &str = r#"#!/bin/sh
reply() { printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$1" "$2"; }
env > env.txt
while IFS= read -r line; do
  id=$(printf '%s' "$line" | grep -o '"id":[0-9][0-9]*' | head -1 | cut -d: -f2)
  case "$line" in
    *'"method":"plugin.hello"'*)
      reply "$id" "{\"id\":\"$PACER_PLUGIN_ID\",\"version\":\"1.0.0\",\"protocol\":\"$PACER_PLUGIN_PROTOCOL\",\"contributes\":[\"usage\",\"notifier\",\"observation\"],\"features\":[]}"; continue;;
  esac
  printf '%s\n' "$line" >> calls.txt
  how=$(cat how 2>/dev/null)
  [ "$how" = hang ] && continue
  [ "$how" = die ] && exit 3
  case "$line" in
    *'"method":"usage.read"'*) reply "$id" "$(cat usage.reply)";;
    *'"method":"notifier.deliver"'*) reply "$id" "$(cat notifier.reply)";;
    *'"method":"observation.observe"'*)
      ask=$(printf '%s' "$line" | sed 's/.*"params":{\(.*\)}}$/\1/')
      case "$line" in *'"method":"models"'*) reply "$id" "[{$ask,\"state\":\"known\",\"observedAt\":1,\"expiresAt\":9999999999,\"value\":{\"models\":[{\"id\":\"from-plugin\"}]}}]";;
        *'"method":"health"'*) reply "$id" '"nonsense"';;
        *) reply "$id" '[]';;
      esac;;
    *) reply "$id" '{}';;
  esac
done
"#;

const STRATEGY: &str = "planner: claude-code\naccounts:\n  claude: {kind: claude}\n  codex: {kind: codex, usage: quota}\nrunners:\n  codex: {}\nrouting:\n  - default: [codex]\ndispatch: {timeoutMs: 8000}\n";

struct World {
    sb: Sandbox,
    dir: PathBuf,
}

fn now() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs_f64()
}

/// The plugin installed and granted (unless `grant` is false), with the bundled plugins `off`.
fn world(off: &str, grant: bool) -> World {
    let mut sb = Sandbox::new(Opts::core_off());
    sb.set_env("PACER_LOGIN_ENV", "off");
    sb.set_env("PACER_KEY_OTHER", "sk-not-for-plugins");
    for name in ["claude", "codex", "opencode", "launchctl", "systemctl"] {
        sb.stub_script(name, "exit 127");
    }
    let home = sb.pacer_home();
    let capabilities = ["log", "fs.read", "usage.state", "process.spawn"];
    let granted = if grant {
        format!(
            "  installed:\n    {ID}: {{version: 1.0.0, capabilities: [{}], mcpTools: [], policy: false}}\n",
            capabilities.join(", ")
        )
    } else {
        String::new()
    };
    let plugins = format!("plugins:\n  disabled: [{off}]\n{granted}");
    fs::write(home.join("strategy.yaml"), format!("{STRATEGY}{plugins}")).unwrap();
    let root = home.join("plugins");
    let dir = root.join(ID);
    fs::create_dir_all(&dir).unwrap();
    let put = |name: &str, text: &str, mode: u32| {
        fs::write(dir.join(name), text).unwrap();
        fs::set_permissions(dir.join(name), PermissionsExt::from_mode(mode)).unwrap();
    };
    for path in [&root, &dir] {
        fs::set_permissions(path, PermissionsExt::from_mode(0o755)).unwrap();
    }
    let manifest = json!({
        "id": ID, "version": "1.0.0", "publisher": "fixture", "host": ">=1.13.0", "tier": "free",
        "reentrant": false, "entry": "run.sh",
        "capabilities": [{"name": "log"}, {"name": "fs.read", "scopes": ["${ACCOUNT_HOME}/sessions/**"]},
            {"name": "usage.state"}, {"name": "process.spawn", "scopes": ["codex"]}],
        "contributes": {"usage": {"providers": ["codex"]}, "notifier": {}, "observation": {}},
    });
    put("pacer-plugin.json", &manifest.to_string(), 0o644);
    put("run.sh", DRIVER, 0o755);
    let reading = json!({"windows": [{"name": "weekly", "usedPct": 37, "resetsAt": now() + 90_000.0,
        "lengthS": 604_800, "paced": true}], "capturedAt": now() - 5.0, "stale": false, "source": "provider-cli"});
    put("usage.reply", &reading.to_string(), 0o644);
    put("notifier.reply", "{\"delivered\":true}", 0o644);
    World { sb, dir }
}

impl World {
    fn ok(&self, service: &Service, op: &str, params: Value) -> Value {
        let reply = self.sb.http(service, op, params);
        assert_eq!(reply.status, 200, "{op}: {}", reply.body);
        reply.json()["result"].clone()
    }
    fn calls(&self, method: &str) -> Vec<Value> {
        fs::read_to_string(self.dir.join("calls.txt"))
            .unwrap_or_default()
            .lines()
            .map(|l| serde_json::from_str::<Value>(l).unwrap())
            .filter(|c| c["method"] == method)
            .map(|c| c["params"].clone())
            .collect()
    }
    /// The codex account's reading in the status, after a refresh the person asked for.
    fn codex(&self, service: &Service) -> Value {
        self.ok(service, "limits.refresh", json!({"account": "codex"}));
        let status = self.ok(service, "routing.status", json!({}));
        (status["providers"].as_array().unwrap().iter())
            .find(|p| p["id"] == "codex")
            .cloned()
            .unwrap()
    }
    /// A failed task whose notification is still owed: the pump delivers it after the start.
    fn owe_notification(&self) -> PathBuf {
        let settings = self.sb.pacer_home().join("settings.json");
        fs::write(settings, r#"{"notifications":"all"}"#).unwrap();
        let link = self.sb.pacer_home().join("link");
        fs::create_dir_all(&link).unwrap();
        let handoff = link.join("pump-notifications.json");
        let event = json!([{"type": "task", "data": {"id": "t-owed", "state": "failed",
            "updatedAt": now() - 5.0, "goal": "Fix it"}}]);
        fs::write(&handoff, event.to_string()).unwrap();
        handoff
    }
    fn told(&self) -> usize {
        let owed = |m: &&Value| m["key"].as_str().unwrap().starts_with("task:t-owed:failed");
        self.calls("notifier.deliver").iter().filter(owed).count()
    }
}

/// The first failing probe: `no enabled plugin reads codex usage` while an installed one does.
#[test]
fn an_installed_usage_reader_answers_when_the_bundled_one_is_off() {
    let w = world("pacer-usage", true);
    let service = w.sb.serve_ready();
    let codex = w.codex(&service);
    assert_eq!(codex["windows"][0]["usedPct"], 37, "{codex}");
    let asked = w.calls("usage.read").pop().unwrap();
    assert_eq!(asked["provider"], "codex");
    assert_eq!(
        asked["account"],
        json!({"name": "codex", "kind": "codex", "source": "default"})
    );
    // Its environment is the sealed one.
    let env = fs::read_to_string(w.dir.join("env.txt")).unwrap();
    assert!(!env.contains("sk-not-for-plugins"), "{env}");
}

/// Bundled first: with `pacer-usage` on, the installed reader for the same provider is not asked. The
/// same plugin is asked for what the bundled ones do not take from it.
#[test]
fn the_bundled_usage_reader_goes_first_and_the_rest_is_still_asked() {
    let w = world("", true);
    let service = w.sb.serve_ready();
    let codex = w.codex(&service);
    assert_ne!(codex["windows"][0]["usedPct"], 37, "{codex}");
    w.ok(&service, "dispatch.refresh", json!({"force": true}));
    assert!(w.calls("usage.read").is_empty());
    assert!(!w.calls("observation.observe").is_empty());
}

/// A reader that is not granted, lies, dies or hangs: the reason is shown, and status answers.
#[test]
fn a_bad_or_refused_usage_reader_is_a_reason_not_a_reading() {
    let w = world("pacer-usage", false);
    let service = w.sb.serve_ready();
    let codex = w.codex(&service);
    let text = "no enabled plugin reads codex usage (pacer plugin list)";
    assert!(codex.to_string().contains(text), "{codex}");
    assert!(
        !w.dir.join("env.txt").exists(),
        "it was started without a grant"
    );
    drop(service);

    let w = world("pacer-usage", true);
    fs::write(w.dir.join("usage.reply"), "{\"windows\":7}").unwrap();
    let service = w.sb.serve_ready();
    let codex = w.codex(&service);
    let text = "CoreError: usage reader returned an invalid reading";
    assert!(codex.to_string().contains(text), "{codex}");
    assert_eq!(codex["errorCode"], "plugin_refused", "{codex}");
    fs::write(w.dir.join("how"), "die").unwrap();
    let codex = w.codex(&service);
    assert!(codex.to_string().contains("exited with code 3"), "{codex}");
    drop(service);

    let w = world("pacer-usage", true);
    fs::write(w.dir.join("how"), "hang").unwrap();
    let service = w.sb.serve();
    let hung = w.sb.wait_until(Duration::from_secs(60), || {
        !w.calls("usage.read").is_empty()
    });
    assert!(hung, "the usage loop never asked");
    // While it hangs, a status read answers from what there is.
    let started = Instant::now();
    w.ok(&service, "routing.status", json!({}));
    assert!(
        started.elapsed() < Duration::from_secs(13),
        "{:?}",
        started.elapsed()
    );
    let codex = w.codex(&service);
    assert!(
        codex.to_string().contains("usage source codex timed out"),
        "{codex}"
    );
}

/// The second failing probe: `dispatch.refresh` never asked the plugin. What it knows reaches the models
/// routing reads, under its own name; what it gets wrong is an error row and the refresh is `partial`.
#[test]
fn an_installed_observation_source_feeds_the_models() {
    let w = world("", true);
    let service = w.sb.serve_ready();
    let out = w.ok(&service, "dispatch.refresh", json!({"force": true}));
    let asked = w.calls("observation.observe");
    let methods: Vec<&str> = asked[..5]
        .iter()
        .map(|a| a["method"].as_str().unwrap())
        .collect();
    for method in ["models", "capabilities", "usage", "health", "actual-model"] {
        assert!(methods.contains(&method), "{methods:?}");
    }
    assert_eq!(out["state"], "partial", "{out}");
    assert!(out["errors"].as_u64().unwrap() >= 1, "{out}");
    let models = w.ok(&service, "dispatch.models", json!({}));
    let source = format!("plugin:{ID}");
    let from = |m: &Value| {
        m["model"]["id"] == "from-plugin" && m["source"] == source && m["runner"] == "codex"
    };
    let advertised = models["advertised"].as_array().unwrap();
    assert!(advertised.iter().any(from), "{models}");
    // Off, it is not asked, and the refresh is clean again.
    w.ok(&service, "plugin.disable", json!({"id": ID}));
    let before = w.calls("observation.observe").len();
    let out = w.ok(&service, "dispatch.refresh", json!({"force": true}));
    assert_eq!(out["state"], "ok", "{out}");
    assert_eq!(w.calls("observation.observe").len(), before);
}

/// A hung source costs a refresh `dispatch.timeoutMs`, once, and nothing else waits for it.
#[test]
fn a_hung_observation_source_is_bounded() {
    let w = world("", true);
    let path = w.sb.pacer_home().join("strategy.yaml");
    let text = fs::read_to_string(&path).unwrap();
    fs::write(&path, text.replace("timeoutMs: 8000", "timeoutMs: 700")).unwrap();
    fs::write(w.dir.join("how"), "hang").unwrap();
    let service = w.sb.serve_ready();
    let started = Instant::now();
    let out = w.ok(&service, "dispatch.refresh", json!({"force": true}));
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "{:?}",
        started.elapsed()
    );
    assert_eq!(out["state"], "partial", "{out}");
    let started = Instant::now();
    w.ok(&service, "routing.status", json!({}));
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "{:?}",
        started.elapsed()
    );
}

/// With no app or browser to show it, the installed notifier (`fx-tools` sorts before `pacer-notify`) is
/// told once and the desktop command does not run.
#[test]
fn an_installed_notifier_is_told_once_and_the_desktop_one_is_not_needed() {
    let w = world("", true);
    let log = w.sb.scratch("os").join("ran");
    for name in ["osascript", "notify-send"] {
        w.sb.stub_script(name, &format!("echo \"$*\" >> '{}'", log.display()));
    }
    let handoff = w.owe_notification();
    let service = w.sb.serve();
    assert!(w.sb.wait_until(Duration::from_secs(40), || w.told() > 0
        && !handoff.exists()));
    let owed = (w.calls("notifier.deliver").into_iter())
        .find(|m| m["key"].as_str().unwrap().starts_with("task:t-owed:"))
        .unwrap();
    assert_eq!(owed["title"], "Task failed");
    assert_eq!(owed["body"], "Fix it");
    assert_eq!(owed["url"], "/app/#/tasks/t-owed");
    assert_eq!(owed.as_object().unwrap().len(), 4, "{owed}");
    let ledger = fs::read_to_string(w.sb.pacer_home().join("state/notified.json")).unwrap();
    assert!(ledger.contains("task:t-owed:failed"), "{ledger}");
    std::thread::sleep(Duration::from_secs(3));
    assert_eq!(w.told(), 1);
    assert!(!log.exists(), "{:?}", fs::read_to_string(&log));
    drop(service);
}

/// One that declines falls through to the desktop command; with that one off too it stays owed.
#[test]
fn a_declining_notifier_falls_back_to_the_desktop_command_or_leaves_it_owed() {
    let w = world("", true);
    fs::write(w.dir.join("notifier.reply"), "{\"delivered\":\"yes\"}").unwrap();
    let log = w.sb.scratch("os").join("ran");
    for name in ["osascript", "notify-send"] {
        w.sb.stub_script(name, &format!("echo \"$*\" >> '{}'", log.display()));
    }
    let handoff = w.owe_notification();
    let service = w.sb.serve();
    assert!(w.sb.wait_until(Duration::from_secs(40), || !handoff.exists()));
    assert_eq!(w.told(), 1);
    assert!(
        fs::read_to_string(&log)
            .unwrap()
            .contains("Task failed Fix it")
    );
    let line =
        fs::read_to_string(w.sb.pacer_home().join(format!("logs/plugins/{ID}.log"))).unwrap();
    assert!(line.contains("[warn] notifier.deliver failed"), "{line}");
    drop(service);

    let w = world("pacer-notify", true);
    fs::write(w.dir.join("notifier.reply"), "{\"delivered\":false}").unwrap();
    let handoff = w.owe_notification();
    let service = w.sb.serve();
    assert!(
        w.sb.wait_until(Duration::from_secs(40), || w.told() >= 2),
        "it is not retried"
    );
    assert!(handoff.exists());
    fs::write(w.dir.join("notifier.reply"), "{\"delivered\":true}").unwrap();
    assert!(w.sb.wait_until(Duration::from_secs(40), || !handoff.exists()));
    drop(service);
}

/// A plugins folder pacer will not list (writable by the group, a link, a file, unreadable) takes only the
/// installed plugins away. What pacer does itself goes on as with none installed, one activity line says
/// why, and a policy plugin that cannot be read any more still refuses new work.
#[test]
fn an_unusable_plugins_folder_leaves_pacers_own_features_and_closes_a_closed_policy() {
    for case in ["writable by the group", "a link", "a file", "unreadable"] {
        let w = world("", true);
        let home = w.sb.pacer_home();
        let strategy = home.join("strategy.yaml");
        let text = fs::read_to_string(&strategy).unwrap();
        let grant =
            "    fx-policy: {version: 1.0.0, capabilities: [log], mcpTools: [], policy: true}\n";
        let closed = text.replace(
            "  installed:\n",
            &format!("  policy: {{mode: closed}}\n  installed:\n{grant}"),
        );
        assert_ne!(closed, text);
        fs::write(&strategy, closed).unwrap();
        let policy = home.join("plugins/fx-policy");
        fs::create_dir(&policy).unwrap();
        fs::set_permissions(&policy, PermissionsExt::from_mode(0o755)).unwrap();
        let manifest = json!({"id": "fx-policy", "version": "1.0.0", "publisher": "fixture", "host": ">=1.13.0",
            "tier": "free", "reentrant": false, "entry": "run.sh", "capabilities": [{"name": "log"}],
            "contributes": {"policy": {}}});
        fs::write(policy.join("pacer-plugin.json"), manifest.to_string()).unwrap();
        fs::set_permissions(
            policy.join("pacer-plugin.json"),
            PermissionsExt::from_mode(0o644),
        )
        .unwrap();
        fs::write(policy.join("run.sh"), DRIVER).unwrap();
        fs::set_permissions(policy.join("run.sh"), PermissionsExt::from_mode(0o755)).unwrap();

        let sessions = w.sb.home().join(".codex/sessions/2026/12");
        fs::create_dir_all(&sessions).unwrap();
        let date = std::process::Command::new("date")
            .args(["-u", "+%Y-%m-%dT%H:%M:%SZ"])
            .output()
            .unwrap();
        let at = String::from_utf8(date.stdout).unwrap().trim().to_owned();
        let event = json!({"timestamp": at, "payload": {"rate_limits": {"primary":
            {"used_percent": 12.0, "window_minutes": 10080, "resets_at": now() + 90_000.0}}}});
        fs::write(sessions.join("rollout-a.jsonl"), format!("{event}\n")).unwrap();
        let log = w.sb.scratch("os").join("ran");
        for name in ["osascript", "notify-send"] {
            w.sb.stub_script(name, &format!("echo \"$*\" >> '{}'", log.display()));
        }
        let handoff = w.owe_notification();

        let root = home.join("plugins");
        let aside = home.join("aside");
        match case {
            "writable by the group" => {
                fs::set_permissions(&root, PermissionsExt::from_mode(0o775)).unwrap();
            }
            "unreadable" => fs::set_permissions(&root, PermissionsExt::from_mode(0o000)).unwrap(),
            _ => {
                fs::rename(&root, &aside).unwrap();
                if case == "a link" {
                    std::os::unix::fs::symlink(&aside, &root).unwrap();
                } else {
                    fs::write(&root, "not a folder").unwrap();
                }
            }
        }
        let service = w.sb.serve_ready();
        let codex = w.codex(&service);
        assert_eq!(codex["windows"][0]["usedPct"], 12.0, "{case}: {codex}");
        for _ in 0..2 {
            let out = w.ok(&service, "dispatch.refresh", json!({"force": true}));
            assert_eq!(out["state"], "ok", "{case}: {out}");
        }
        assert!(
            w.sb.wait_until(Duration::from_secs(40), || !handoff.exists()),
            "{case}"
        );
        let shown = fs::read_to_string(&log).unwrap();
        assert!(shown.contains("Task failed Fix it"), "{case}: {shown}");
        let activity = fs::read_to_string(home.join("state/activity.jsonl")).unwrap();
        let why = "Installed plugins are not used: the plugins folder ";
        assert_eq!(activity.matches(why).count(), 1, "{case}: {activity}");

        let brief = json!({"goal": "x", "repo": w.sb.repo(), "difficulty": "simple"});
        let refused = w.sb.http(&service, "task.delegate", brief);
        assert_ne!(refused.status, 200, "{case}: {}", refused.body);
        assert!(
            refused
                .body
                .contains("Granted plugin fx-policy cannot be verified"),
            "{case}: {}",
            refused.body
        );
        let tasks = w.ok(&service, "task.list", json!({}));
        assert_eq!(tasks["tasks"], json!([]), "{case}");
        drop(service);
        if case == "unreadable" {
            fs::set_permissions(&root, PermissionsExt::from_mode(0o755)).unwrap();
        }
        assert!(
            !root.join(ID).join("env.txt").exists(),
            "{case}: a plugin was started"
        );
    }
}
