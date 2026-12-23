//! EXT1: installed usage readers, notifiers and observation sources behind
//! `pacer_plugin_ops::consumers`, through the real host. The plugin is a `/bin/sh` driver: for each call
//! it keeps the call, sends the requests of `<method>.reqs` and keeps every answer, then does what its
//! `<method>.how` says (hang, die, error) or replies with `<method>.reply`. Programs are stubs on a
//! temporary `PATH`.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::result_large_err)]
mod support;
use pacer_plugin_ops::{
    config::edit_config,
    consumers::{AskError, ConsumerPlugins, UsageAsk, provider},
};
use pacer_plugin_registry::{Host, policy};
use serde_json::{Value, json};
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};
use support::Fx;

const ID: &str = "fx-consumer";
const DRIVER: &str = r#"#!/bin/sh
reply() { printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$1" "$2"; }
while IFS= read -r line; do
  case "$line" in *'"method":"$/cancel"'*) echo cancel >> cancel.txt; continue;; esac
  id=$(printf '%s' "$line" | grep -o '"id":[0-9][0-9]*' | head -1 | cut -d: -f2)
  case "$line" in
    *'"method":"plugin.hello"'*)
      points=$(cat points 2>/dev/null || echo '["usage","notifier","observation"]')
      reply "$id" "{\"id\":\"$PACER_PLUGIN_ID\",\"version\":\"1.0.0\",\"protocol\":\"$PACER_PLUGIN_PROTOCOL\",\"contributes\":$points,\"features\":[]}";;
    *)
      m=$(printf '%s' "$line" | grep -o '"method":"[a-z]*\.[A-Za-z]*"' | head -1 | cut -d'"' -f4)
      printf '%s\n' "$line" >> calls.txt
      if [ -f "$m.reqs" ]; then
        while IFS= read -r req <&3; do
          printf '%s\n' "$req"; IFS= read -r ans; printf '%s\n' "$ans" >> ans.txt
        done 3< "$m.reqs"
      fi
      case "$(cat "$m.how" 2>/dev/null)" in
        hang) continue;;
        die) exit 3;;
        error) printf '{"jsonrpc":"2.0","id":%s,"error":{"code":-32000,"message":"no login here","data":{"code":"not_allowed"}}}\n' "$id"; continue;;
      esac
      reply "$id" "$(cat "$m.reply")";;
  esac
done
"#;

struct World {
    fx: Fx,
    // Held: the plugins answer until the guards drop.
    _providers: policy::Providers,
    _host: Arc<Host>,
    plugins: Arc<dyn ConsumerPlugins>,
    bin: PathBuf,
}

fn executable(path: &Path, text: &str) {
    fs::write(path, text).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

fn install(fx: &Fx, id: &str) {
    let mut m = support::manifest(id);
    m["capabilities"] = json!([
        {"name": "log"},
        {"name": "fs.read", "scopes": ["${ACCOUNT_HOME}/sessions/**"]},
        {"name": "usage.state"},
        {"name": "process.spawn", "scopes": ["codex", "arkcli", "osascript", "notify-send", "sh"]},
    ]);
    m["contributes"] =
        json!({"usage": {"providers": ["codex"]}, "notifier": {}, "observation": {}});
    let dir = fx.install_with(id, m);
    executable(&dir.join("run.sh"), DRIVER);
    let grant = json!({"version": "1.0.0", "mcpTools": [], "policy": false,
        "capabilities": ["log", "fs.read", "usage.state", "process.spawn"]});
    edit_config(&fx.ctx, id, Some(false), Some(Some(grant))).unwrap();
}

fn world() -> World {
    let mut fx = Fx::new();
    let bin = fx.ctx.home.join("bin");
    fs::create_dir_all(&bin).unwrap();
    for (key, value) in [
        ("PATH", format!("{}:/usr/bin:/bin", bin.display())),
        ("ARK_API_KEY", "ark-key".into()),
        ("SECRET_TOKEN", "do-not-pass".into()),
    ] {
        fx.ctx.env.insert(key.into(), value);
    }
    install(&fx, ID);
    let host = fx.host();
    let providers = policy::register(&host);
    let plugins = provider(&fx.ctx.pacer_home).expect("the host answers for its home");
    World {
        fx,
        _providers: providers,
        _host: host,
        plugins,
        bin,
    }
}

fn req(n: u32, method: &str, params: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": 900 + n, "method": method, "params": params})
}

fn reading() -> Value {
    json!({"windows": [{"name": "5h", "usedPct": 41, "resetsAt": null, "lengthS": 18000, "paced": true}],
        "capturedAt": 5, "stale": false})
}

impl World {
    fn file(&self, name: &str) -> PathBuf {
        self.fx.dir(ID).join(name)
    }
    fn lines(&self, name: &str) -> Vec<Value> {
        fs::read_to_string(self.file(name))
            .unwrap_or_default()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }
    fn script(&self, method: &str, reqs: &[Value], reply: &Value) {
        let lines: String = reqs.iter().map(|r| format!("{r}\n")).collect();
        fs::write(self.file(&format!("{method}.reqs")), lines).unwrap();
        fs::write(self.file(&format!("{method}.reply")), reply.to_string()).unwrap();
    }
    fn how(&self, method: &str, how: &str) {
        fs::write(self.file(&format!("{method}.how")), how).unwrap();
    }
    fn account(&self) -> PathBuf {
        self.fx.ctx.home.join("acct")
    }
    async fn usage(&self, resources: Value) -> Result<Value, AskError> {
        let ask = UsageAsk {
            params: json!({"provider": "codex"}),
            resources,
            account_home: Some(self.account().display().to_string()),
        };
        self.plugins.usage(&self.fx.ctx, ID, ask).await
    }
    fn code(error: AskError) -> (String, String) {
        match error {
            AskError::Pacer(e) => (format!("{:?}", e.code), e.message),
            AskError::Plugin(m) => ("plugin".into(), m),
        }
    }
}

fn none() -> Value {
    json!({"reads": [], "commands": [], "stores": []})
}

/// The Codex issue: list and read the account's session logs, keep cursors, run one live read.
#[tokio::test(flavor = "multi_thread")]
async fn a_usage_reader_gets_the_accounts_logs_its_store_and_one_live_read() {
    let w = world();
    let sessions = w.account().join("sessions");
    let day = sessions.join("2026/01");
    fs::create_dir_all(&day).unwrap();
    let log = day.join("rollout-a.jsonl");
    fs::write(&log, "LOGGED").unwrap();
    fs::write(day.join("notes.txt"), "PRIVATE").unwrap();
    fs::write(w.account().join("auth.json"), "PRIVATE").unwrap();
    std::os::unix::fs::symlink(
        w.account().join("auth.json"),
        day.join("rollout-link.jsonl"),
    )
    .unwrap();
    executable(
        &w.bin.join("codex"),
        "#!/bin/sh\necho \"$CODEX_HOME|$SECRET_TOKEN\"\nwhile read -r l; do :; done\n",
    );
    let live = json!(["codex", "-s", "read-only", "-a", "never", "app-server"]);
    let text = |p: &Path| p.display().to_string();
    w.script(
        "usage.read",
        &[
            req(
                1,
                "capability.fs.list",
                json!({"dir": text(&sessions), "glob": "**/rollout-*.jsonl"}),
            ),
            req(2, "capability.fs.read", json!({"path": text(&log)})),
            req(3, "capability.fs.stat", json!({"path": text(&sessions)})),
            req(
                4,
                "capability.fs.read",
                json!({"path": text(&day.join("notes.txt"))}),
            ),
            req(
                5,
                "capability.fs.read",
                json!({"path": text(&w.account().join("auth.json"))}),
            ),
            req(
                6,
                "capability.fs.read",
                json!({"path": text(&day.join("rollout-link.jsonl"))}),
            ),
            req(
                7,
                "capability.fs.read",
                json!({"path": text(&day.join("rollout-none.jsonl"))}),
            ),
            req(
                8,
                "capability.usage.state.begin",
                json!({"store": "codex-cursors"}),
            ),
            req(
                9,
                "capability.process.spawn",
                json!({"argv": live, "timeoutMs": 2000}),
            ),
            req(
                10,
                "capability.process.spawn",
                json!({"argv": live, "timeoutMs": 2000}),
            ),
            req(
                11,
                "capability.process.spawn",
                json!({"argv": ["sh", "-c", "id"], "timeoutMs": 2000}),
            ),
        ],
        &reading(),
    );
    let answer = w
        .usage(json!({
            "reads": [{"path": text(&sessions), "kind": "codex-logs"}],
            "commands": [{"argv": live, "timeoutMs": 10_000, "mode": "codex-live",
                "env": {"PATH": w.fx.ctx.env["PATH"], "CODEX_HOME": text(&w.account())}}],
            "stores": [{"id": "codex-cursors", "kind": "cursors", "version": 4, "root": text(&sessions),
                "path": text(&w.fx.ctx.pacer_home.join("state/codex-cursors.json"))}],
        }))
        .await;
    assert_eq!(answer.unwrap(), reading());
    let answers = w.lines("ans.txt");
    let result = |n: usize| &answers[n - 1]["result"];
    let refused = |n: usize| {
        answers[n - 1]["error"]["data"]["code"]
            .as_str()
            .unwrap_or("-")
    };
    assert_eq!(
        result(1)["files"].as_array().unwrap().len(),
        1,
        "{}",
        answers[0]
    );
    assert_eq!(result(1)["files"][0]["path"], text(&log));
    assert_eq!(result(2)["text"], "LOGGED", "{}", answers[1]);
    assert_eq!(result(3)["info"]["path"], text(&sessions), "{}", answers[2]);
    for n in [4, 5, 6] {
        assert_eq!(refused(n), "capability_denied", "{}", answers[n - 1]);
    }
    assert_eq!(result(7), &json!({"missing": true}));
    assert!(answers[7].get("result").is_some(), "{}", answers[7]);
    assert!(
        result(9)["stdout"]
            .as_str()
            .unwrap()
            .contains(&format!("{}|\n", text(&w.account()))),
        "{}",
        answers[8]
    );
    assert_eq!(refused(10), "capability_denied", "one live read per call");
    assert_eq!(refused(11), "capability_denied");
    assert!(!answers.iter().any(|a| a.to_string().contains("PRIVATE")));
}

/// A provider command gets TypeScript's minimal environment; one that is not installed answers 127.
#[tokio::test(flavor = "multi_thread")]
async fn a_provider_command_gets_its_own_environment_and_a_missing_one_answers_127() {
    let w = world();
    let argv = json!(["arkcli", "usage"]);
    let issue = json!({"reads": [], "stores": [], "commands": [{"argv": argv, "timeoutMs": 8000}]});
    w.script(
        "usage.read",
        &[req(
            1,
            "capability.process.spawn",
            json!({"argv": argv, "timeoutMs": 8000}),
        )],
        &reading(),
    );
    w.usage(issue.clone()).await.unwrap();
    executable(
        &w.bin.join("arkcli"),
        "#!/bin/sh\necho \"$ARK_API_KEY|$SECRET_TOKEN|\"\n",
    );
    w.usage(issue).await.unwrap();
    let answers = w.lines("ans.txt");
    assert_eq!(answers[0]["result"]["code"], 127, "{}", answers[0]);
    assert_eq!(answers[0]["result"]["stderr"], "arkcli not found");
    assert_eq!(
        answers[1]["result"]["stdout"], "ark-key||\n",
        "{}",
        answers[1]
    );
}

/// A reader that lies, fails, dies or does not serve usage: each is one refusal, never a reading.
#[tokio::test(flavor = "multi_thread")]
async fn a_bad_usage_reader_is_an_error_with_the_typescript_text() {
    let w = world();
    let ask = async || World::code(w.usage(none()).await.unwrap_err());
    w.script("usage.read", &[], &json!({"windows": "many"}));
    assert_eq!(
        ask().await,
        (
            "PluginRefused".into(),
            "usage reader returned an invalid reading".into()
        )
    );
    w.how("usage.read", "error");
    assert_eq!(ask().await, ("plugin".into(), "no login here".into()));
    w.how("usage.read", "die");
    assert_eq!(
        ask().await,
        (
            "PluginUnavailable".into(),
            format!("usage.read: plugin {ID} exited with code 3")
        )
    );
    fs::write(w.file("points"), "[\"notifier\"]").unwrap();
    assert_eq!(
        ask().await,
        (
            "PluginUnavailable".into(),
            format!("plugin {ID} does not serve usage")
        )
    );
    edit_config(&w.fx.ctx, ID, Some(true), None).unwrap();
    assert_eq!(
        ask().await,
        (
            "PluginUnavailable".into(),
            format!("plugin {ID} is disabled")
        )
    );
}

/// A notifier is told the four fields and may run the platform's command with this text only.
#[tokio::test(flavor = "multi_thread")]
async fn a_notifier_runs_only_this_messages_command() {
    let w = world();
    let (program, fixed): (&str, Vec<&str>) = if cfg!(target_os = "macos") {
        (
            "osascript",
            vec![
                "osascript",
                "-e",
                "on run argv",
                "-e",
                "display notification (item 2 of argv) with title (item 1 of argv)",
                "-e",
                "end run",
            ],
        )
    } else {
        ("notify-send", vec!["notify-send", "--"])
    };
    executable(
        &w.bin.join(program),
        "#!/bin/sh\necho \"$*|$SECRET_TOKEN|\"\n",
    );
    let argv = |body: &str| {
        let mut all = fixed.clone();
        all.extend(["Title", body]);
        json!({"argv": all, "timeoutMs": 5000})
    };
    w.script(
        "notifier.deliver",
        &[
            req(1, "capability.process.spawn", argv("Body")),
            req(2, "capability.process.spawn", argv("Other")),
        ],
        &json!({"delivered": true}),
    );
    let message = json!({"key": "k", "title": "Title", "body": "Body", "url": "/app/#/"});
    assert!(w.plugins.notify(&w.fx.ctx, ID, message.clone()).unwrap());
    assert_eq!(w.lines("calls.txt")[0]["params"], message);
    let answers = w.lines("ans.txt");
    assert!(
        answers[0]["result"]["stdout"]
            .as_str()
            .unwrap()
            .ends_with("Title Body||\n"),
        "{}",
        answers[0]
    );
    assert_eq!(answers[1]["error"]["data"]["code"], "capability_denied");
    for (reply, delivered) in [
        (json!({"delivered": false}), Some(false)),
        (json!({"delivered": 1}), None),
    ] {
        w.script("notifier.deliver", &[], &reply);
        assert_eq!(
            w.plugins.notify(&w.fx.ctx, ID, message.clone()).ok(),
            delivered
        );
    }
}

fn asks(n: usize) -> Vec<(String, Value)> {
    (0..n)
        .map(|i| {
            (
                ID.to_owned(),
                json!({"scope": {"runner": i}, "method": "health"}),
            )
        })
        .collect()
}

/// Every ask has one answer in its place; the wait is one bound for them all, and a hung plugin is
/// cancelled at the method's own deadline.
#[tokio::test(flavor = "multi_thread")]
async fn observations_are_asked_together_and_waited_for_once() {
    let w = world();
    w.script("observation.observe", &[], &json!([{"row": 1}]));
    let long = Duration::from_secs(20);
    let answers = w.plugins.observe(&w.fx.ctx, asks(3), long);
    assert_eq!(answers, vec![Some(json!([{"row": 1}])); 3]);
    let mut asked: Vec<u64> = (w.lines("calls.txt").iter())
        .map(|c| c["params"]["scope"]["runner"].as_u64().unwrap())
        .collect();
    asked.sort_unstable();
    assert_eq!(asked, [0, 1, 2], "each once");
    // 8 may run and 32 wait: the rest are refused at once.
    let answers = w.plugins.observe(&w.fx.ctx, asks(45), long);
    assert_eq!(answers.iter().filter(|a| a.is_some()).count(), 40);
    assert!(answers[40..].iter().all(Option::is_none));

    w.how("observation.observe", "hang");
    let started = Instant::now();
    let answers = w
        .plugins
        .observe(&w.fx.ctx, asks(4), Duration::from_millis(400));
    assert_eq!(answers, vec![None; 4]);
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "{:?}",
        started.elapsed()
    );
    tokio::time::sleep(Duration::from_secs(6)).await;
    assert!(
        w.file("cancel.txt").exists(),
        "the hung call was not cancelled"
    );
}

/// `reentrant: true`: calls share the child, so slow answers overlap; each carries its own token.
#[tokio::test(flavor = "multi_thread")]
async fn a_reentrant_plugins_calls_overlap() {
    let w = world();
    let path = w.file("pacer-plugin.json");
    let mut manifest: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    manifest["reentrant"] = json!(true);
    fs::write(&path, manifest.to_string()).unwrap();
    // It answers no call before it has all three.
    executable(
        &w.file("run.sh"),
        r#"#!/bin/sh
held=''
while IFS= read -r line; do
  id=$(printf '%s' "$line" | grep -o '"id":[0-9][0-9]*' | head -1 | cut -d: -f2)
  case "$line" in
    *'"method":"plugin.hello"'*) printf '{"jsonrpc":"2.0","id":%s,"result":{"id":"%s","version":"1.0.0","protocol":"%s","contributes":["observation"],"features":[]}}\n' "$id" "$PACER_PLUGIN_ID" "$PACER_PLUGIN_PROTOCOL";;
    *'"method":"observation.observe"'*)
      printf '%s\n' "$line" >> calls.txt
      held="$held $id"; set -- $held
      [ $# -eq 3 ] && for one in $held; do printf '{"jsonrpc":"2.0","id":%s,"result":[]}\n' "$one"; done;;
  esac
done
"#,
    );
    let answers = w
        .plugins
        .observe(&w.fx.ctx, asks(3), Duration::from_secs(4));
    assert_eq!(answers, vec![Some(json!([])); 3]);
    let tokens: std::collections::HashSet<String> = w
        .lines("calls.txt")
        .iter()
        .map(|c| c["_meta"]["capabilityCall"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(tokens.len(), 3);
}
