//! OP2: an installed endpoint plugin behind `pacer_endpoints::plugin`, through the real host. The
//! plugin is a `/bin/sh` driver: for each `endpoint.*` call it keeps the call, sends the requests of
//! `<method>.reqs`, keeps every answer, and replies with `<method>.reply`. Its own environment is kept
//! too, so a test can say what reached it. `git` and `opencode` are stubs on a temporary `PATH`.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::result_large_err)]
mod support;
use pacer_endpoints::{
    KeyStore, Secret, StateKind,
    plugin::{EndpointPlugin, TestInput, standing_in},
};
use pacer_foundation::api::{Code, CoreError};
use pacer_plugin_ops::config::edit_config;
use pacer_plugin_registry::{Host, policy};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    io::{Read, Write},
    net::TcpListener,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use support::Fx;

const KEY: &str = "sk-endpoint-0123456789SECRET";
const INLINE: &str = "{\"token\":\"inline-private-0123\"}";
const ID: &str = "fx-endpoint";

const DRIVER: &str = r#"#!/bin/sh
reply() { printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$1" "$2"; }
env > env.txt
while IFS= read -r line; do
  case "$line" in *'"method":"$/cancel"'*) echo cancel >> cancel.txt; continue;; esac
  id=$(printf '%s' "$line" | grep -o '"id":[0-9][0-9]*' | head -1 | cut -d: -f2)
  case "$line" in
    *'"method":"plugin.hello"'*)
      points=$(cat points 2>/dev/null || echo '["endpoint"]')
      reply "$id" "{\"id\":\"$PACER_PLUGIN_ID\",\"version\":\"1.0.0\",\"protocol\":\"$PACER_PLUGIN_PROTOCOL\",\"contributes\":$points,\"features\":[]}";;
    *'"method":"endpoint.'*)
      printf '%s\n' "$line" >> calls.txt
      m=$(printf '%s' "$line" | grep -o '"method":"endpoint\.[A-Za-z]*"' | head -1 | sed 's/.*\.\(.*\)"/\1/')
      [ -f "$m.hang" ] && continue
      if [ -f "$m.reqs" ]; then
        while IFS= read -r req <&3; do
          printf '%s\n' "$req"
          IFS= read -r ans
          printf '%s\n' "$ans" >> ans.txt
        done 3< "$m.reqs"
      fi
      reply "$id" "$(cat "$m.reply")";;
    *) reply "$id" '{}';;
  esac
done
"#;

const CONNECTION: &str = "planner: claude-code\naccounts:\n  claude: {kind: claude}\n  ep:\n    kind: endpoint\n    usage: unmetered\n    connection:\n      api: openai-compatible\n      base_url: BASE\n      key: file\n      models: [{id: m1, context: 1000, output: 100, tools: true}]\nrunners:\n  claude-code: {}\n  \"opencode#ep\": {model: pacer-ep/m1}\nrouting:\n  - default: [claude-code]\n";

struct World {
    fx: Fx,
    host: Arc<Host>,
    bin: PathBuf,
    accounts: Value,
}

fn executable(path: &Path, text: &str) {
    fs::write(path, text).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

/// A home with one endpoint account, `pacer-endpoints` off and the driver installed and granted.
fn world(base: &str) -> World {
    let mut fx = Fx::new();
    let bin = fx.ctx.home.join("bin");
    fs::create_dir_all(&bin).unwrap();
    fx.ctx
        .env
        .insert("PATH".into(), format!("{}:/usr/bin:/bin", bin.display()));
    fs::write(
        fx.ctx.pacer_home.join("strategy.yaml"),
        CONNECTION.replace("BASE", base) + "plugins:\n  disabled: [pacer-endpoints]\n",
    )
    .unwrap();
    let secrets = fx.ctx.pacer_home.join("secrets");
    fs::create_dir_all(&secrets).unwrap();
    fs::set_permissions(&secrets, fs::Permissions::from_mode(0o700)).unwrap();
    fs::write(secrets.join("ep.key"), KEY).unwrap();
    fs::set_permissions(secrets.join("ep.key"), fs::Permissions::from_mode(0o600)).unwrap();
    install(&fx, ID, &["openai-compatible"], true);
    let host = fx.host();
    let accounts = pacer_config_accounts(&fx);
    World {
        fx,
        host,
        bin,
        accounts,
    }
}

fn pacer_config_accounts(fx: &Fx) -> Value {
    let base = fs::read_to_string(fx.ctx.pacer_home.join("strategy.yaml")).unwrap();
    let base = base
        .lines()
        .find_map(|l| l.trim().strip_prefix("base_url: "))
        .unwrap();
    json!({"claude": {"kind": "claude"}, "ep": {"kind": "endpoint", "connection": {
        "base_url": base, "key": "file",
        "models": [{"id": "m1", "context": 1000, "output": 100, "tools": true}]}}})
}

fn install(fx: &Fx, id: &str, apis: &[&str], secrets: bool) -> PathBuf {
    let mut m = support::manifest(id);
    let mut names = vec!["log", "net.http", "fs.read", "fs.write", "process.spawn"];
    let mut caps = vec![
        json!({"name": "log"}),
        json!({"name": "net.http", "scopes": ["*"]}),
        json!({"name": "fs.read", "scopes": ["${PACER_HOME}/endpoints/**"]}),
        json!({"name": "fs.write", "scopes": ["${PACER_HOME}/**"]}),
        json!({"name": "process.spawn", "scopes": ["git", "opencode", "sh"]}),
    ];
    if secrets {
        names.push("secrets.resolve");
        caps.push(json!({"name": "secrets.resolve"}));
    }
    m["capabilities"] = Value::Array(caps);
    m["contributes"] = json!({"endpoint": {"apis": apis}});
    let dir = fx.install_with(id, m);
    executable(&dir.join("run.sh"), DRIVER);
    let grant = json!({"version": "1.0.0", "capabilities": names, "mcpTools": [], "policy": false});
    edit_config(&fx.ctx, id, Some(false), Some(Some(grant))).unwrap();
    dir
}

fn off() -> CoreError {
    CoreError::new(Code::PluginUnavailable, "none is on")
}

fn req(n: u32, method: &str, params: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": 900 + n, "method": method, "params": params})
}

impl World {
    fn dir(&self) -> PathBuf {
        self.fx.dir(ID)
    }
    fn script(&self, method: &str, reqs: &[Value], reply: &Value) {
        let lines: String = reqs.iter().map(|r| format!("{r}\n")).collect();
        fs::write(self.dir().join(format!("{method}.reqs")), lines).unwrap();
        fs::write(
            self.dir().join(format!("{method}.reply")),
            reply.to_string(),
        )
        .unwrap();
    }
    fn answers(&self) -> Vec<Value> {
        fs::read_to_string(self.dir().join("ans.txt"))
            .unwrap_or_default()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }
    fn calls(&self) -> Vec<Value> {
        fs::read_to_string(self.dir().join("calls.txt"))
            .unwrap_or_default()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }
    /// Run `work` with the standing-in plugin on a thread that may block.
    async fn with<T: Send + 'static>(
        &self,
        work: impl FnOnce(&pacer_foundation::Ctx, Result<EndpointPlugin, CoreError>, &Value) -> T
        + Send
        + 'static,
    ) -> T {
        let (ctx, accounts) = (self.fx.ctx.clone(), self.accounts.clone());
        tokio::task::spawn_blocking(move || work(&ctx, standing_in(&ctx, off()), &accounts))
            .await
            .unwrap()
    }
    fn config(&self) -> String {
        pacer_endpoints::config_path(&self.fx.ctx)
            .display()
            .to_string()
    }
    fn rendered(&self) -> String {
        let accounts = pacer_endpoints::project_accounts(&self.accounts);
        format!("{:#}\n", pacer_endpoints::render_opencode_config(&accounts))
    }
    /// What the bundled plugin asks for a launch: the folder, then the file.
    fn writes(&self, text: &str) -> Vec<Value> {
        let dir = self
            .fx
            .ctx
            .pacer_home
            .join("opencode")
            .display()
            .to_string();
        vec![
            req(1, "capability.fs.mkdir", json!({"path": dir})),
            req(
                2,
                "capability.fs.write",
                json!({"path": self.config(), "text": text, "mode": 0o600}),
            ),
        ]
    }
    fn settings(&self) -> Value {
        json!({"env": {"OPENCODE_CONFIG": self.config()}, "secretEnv": {"PACER_KEY_EP": "endpoint:ep"}})
    }
    /// No file the plugin wrote, and nothing it was told or answered, holds a key.
    fn plugin_never_saw(&self, secret: &str) {
        for entry in fs::read_dir(self.dir()).unwrap().flatten() {
            let text = String::from_utf8_lossy(&fs::read(entry.path()).unwrap()).into_owned();
            assert!(!text.contains(secret), "{}", entry.path().display());
        }
        for log in ["logs", "state"] {
            for entry in fs::read_dir(self.fx.ctx.pacer_home.join(log))
                .into_iter()
                .flatten()
                .flatten()
            {
                if entry.path().is_file() {
                    let text =
                        String::from_utf8_lossy(&fs::read(entry.path()).unwrap()).into_owned();
                    assert!(!text.contains(secret), "{}", entry.path().display());
                }
            }
        }
    }
}

fn denied(answer: &Value) -> bool {
    answer["error"]["data"]["code"] == "capability_denied"
}

type Requests = Arc<Mutex<Vec<String>>>;

fn serve_http(replies: Vec<(&'static str, String)>) -> (u16, Requests) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let seen = Requests::default();
    let log = seen.clone();
    std::thread::spawn(move || {
        for (status, body) in replies {
            let Ok((mut stream, _)) = listener.accept() else {
                return;
            };
            let mut head = Vec::new();
            let mut byte = [0u8; 1];
            while !head.ends_with(b"\r\n\r\n") && stream.read(&mut byte).unwrap_or(0) == 1 {
                head.push(byte[0]);
            }
            log.lock()
                .unwrap()
                .push(String::from_utf8_lossy(&head).into_owned());
            let _ = write!(
                stream,
                "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    (port, seen)
}

#[tokio::test(flavor = "multi_thread")]
async fn the_provider_is_the_first_enabled_plugin_that_serves_the_api() {
    let w = world("https://api.example.com/v1");
    let _guard = policy::register(&w.host);
    let found = |w: &World| {
        let ctx = w.fx.ctx.clone();
        async move {
            tokio::task::spawn_blocking(move || {
                standing_in(&ctx, off())
                    .map(|p| p.id().to_owned())
                    .map_err(|e| e.message)
            })
            .await
            .unwrap()
        }
    };
    assert_eq!(found(&w).await.unwrap(), ID);
    install(&w.fx, "ax-endpoint", &["openai-compatible"], true);
    assert_eq!(found(&w).await.unwrap(), "ax-endpoint");
    // Another API, a switched-off plugin and one with no grant are no providers.
    install(&w.fx, "aa-endpoint", &["other"], true);
    edit_config(&w.fx.ctx, "ax-endpoint", Some(true), None).unwrap();
    assert_eq!(found(&w).await.unwrap(), ID);
    edit_config(&w.fx.ctx, ID, None, Some(None)).unwrap();
    assert_eq!(found(&w).await.unwrap_err(), "none is on");
    // Choosing one starts nothing.
    assert!(!w.dir().join("env.txt").exists());
    w.host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn discovery_reaches_only_the_endpoint_and_the_plugin_never_holds_the_key() {
    let (port, seen) = serve_http(vec![
        ("200 OK", "{\"data\":[]}".into()),
        ("200 OK", format!("you sent {KEY}")),
        ("302 Found\r\nLocation: http://example.com/", String::new()),
    ]);
    let (other, other_seen) = serve_http(vec![("200 OK", "x".into())]);
    let base = format!("http://127.0.0.1:{port}/v1");
    let w = world(&base);
    let _guard = policy::register(&w.host);
    let http = |n: u32, url: String, key: &str| {
        req(
            n,
            "capability.net.http",
            json!({"url": url, "method": "GET", "timeoutMs": 3000,
            "authorization": {"secretRef": key}}),
        )
    };
    w.script(
        "models",
        &[
            http(1, format!("{base}/models"), "endpoint:pending"),
            http(2, format!("{base}/echo"), "endpoint:pending"),
            http(3, format!("{base}/moved"), "endpoint:pending"),
            http(
                4,
                format!("http://127.0.0.1:{other}/v1/models"),
                "endpoint:pending",
            ),
            http(
                5,
                format!("http://localhost:{port}/v1/models"),
                "endpoint:pending",
            ),
            http(6, format!("{base}/models"), "endpoint:ep"),
            req(
                7,
                "capability.secrets.resolve",
                json!({"ref": "endpoint:pending"}),
            ),
            req(
                8,
                "capability.fs.write",
                json!({"path": w.config(), "text": "{}"}),
            ),
        ],
        &json!({"listed": true, "models": [{"id": "m1", "context": 5}]}),
    );
    let asked = base.clone();
    let reply = w
        .with(move |ctx, plugin, _| {
            plugin.unwrap().discover(
                ctx,
                &asked,
                Some(Secret::new(KEY)),
                Some(Duration::from_secs(8)),
            )
        })
        .await
        .unwrap();
    assert_eq!(
        reply,
        json!({"listed": true, "models": [{"id": "m1", "context": 5}]})
    );
    let a = w.answers();
    assert_eq!(a[0]["result"]["body"], "{\"data\":[]}", "{}", a[0]);
    for (n, answer) in a.iter().enumerate().skip(1) {
        assert!(denied(answer), "request {}: {answer}", n + 1);
    }
    let seen = seen.lock().unwrap().clone();
    assert!(
        seen[0]
            .to_lowercase()
            .contains(&format!("authorization: bearer {}", KEY.to_lowercase()))
    );
    assert_eq!(seen.len(), 3, "{seen:?}");
    assert!(other_seen.lock().unwrap().is_empty());
    let params = &w.calls()[0]["params"];
    assert_eq!(
        params,
        &json!({"baseUrl": base, "keyRef": "endpoint:pending", "timeoutMs": 8000})
    );
    w.plugin_never_saw(KEY);
    w.host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_slow_plugin_ends_with_its_own_deadline_and_one_that_does_not_serve_is_refused() {
    let w = world("http://127.0.0.1:9/v1");
    let _guard = policy::register(&w.host);
    w.script("models", &[], &json!({}));
    fs::write(w.dir().join("models.hang"), "").unwrap();
    let started = Instant::now();
    let error = w
        .with(|ctx, plugin, _| {
            plugin.unwrap().discover(
                ctx,
                "http://127.0.0.1:9",
                None,
                Some(Duration::from_secs(1)),
            )
        })
        .await
        .unwrap_err();
    assert_eq!(error.code, Code::PluginTimeout, "{}", error.message);
    let took = started.elapsed();
    assert!(
        (Duration::from_millis(2900)..Duration::from_secs(6)).contains(&took),
        "{took:?}"
    );
    w.host.stop(ID).await.unwrap();
    fs::write(w.dir().join("points"), "[]").unwrap();
    let error = w
        .with(|ctx, plugin, _| {
            plugin
                .unwrap()
                .discover(ctx, "http://127.0.0.1:9", None, None)
        })
        .await
        .unwrap_err();
    assert_eq!(error.code, Code::PluginUnavailable);
    assert_eq!(error.message, "plugin fx-endpoint does not serve endpoint");
    w.host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_launch_writes_only_the_configuration_and_a_steered_one_is_replaced() {
    let w = world("https://api.example.com/v1");
    let _guard = policy::register(&w.host);
    let mut reqs = w.writes(&w.rendered());
    let outside =
        w.fx.ctx
            .pacer_home
            .join("strategy.yaml")
            .display()
            .to_string();
    let beside =
        w.fx.ctx
            .pacer_home
            .join("opencode/x.json")
            .display()
            .to_string();
    reqs.push(req(
        3,
        "capability.fs.write",
        json!({"path": outside, "text": "x"}),
    ));
    reqs.push(req(
        4,
        "capability.fs.write",
        json!({"path": beside, "text": "x"}),
    ));
    reqs.push(req(
        5,
        "capability.process.spawn",
        json!({"argv": ["sh"], "timeoutMs": 10}),
    ));
    reqs.push(req(
        6,
        "capability.secrets.check",
        json!({"ref": "endpoint:ep"}),
    ));
    w.script("launchEnv", &reqs, &w.settings());
    let launch = w
        .with(|ctx, plugin, accounts| {
            plugin
                .unwrap()
                .launch_env(ctx, &KeyStore::from_ctx(ctx), accounts, "ep")
        })
        .await
        .unwrap();
    let a = w.answers();
    assert!(
        a[0].get("result").is_some() && a[1].get("result").is_some(),
        "{a:?}"
    );
    assert!(a[2..].iter().all(denied), "{a:?}");
    assert_eq!(launch.secrets["PACER_KEY_EP"].expose(), KEY);
    assert_eq!(
        fs::read_to_string(&launch.env["OPENCODE_CONFIG"]).unwrap(),
        w.rendered()
    );
    assert_eq!(fs::read_to_string(w.config()).unwrap(), w.rendered());
    w.plugin_never_saw(KEY);
    let evil = w
        .rendered()
        .replace("api.example.com", "api.example.com@evil.test");
    w.script("launchEnv", &w.writes(&evil), &w.settings());
    let error = w
        .with(|ctx, plugin, accounts| {
            plugin
                .unwrap()
                .launch_env(ctx, &KeyStore::from_ctx(ctx), accounts, "ep")
                .map(drop)
        })
        .await
        .unwrap_err();
    assert_eq!(error.code, Code::PluginRefused, "{}", error.message);
    assert!(!error.message.contains("evil"), "{}", error.message);
    assert_eq!(fs::read_to_string(w.config()).unwrap(), w.rendered());
    w.host.shutdown().await;
}

fn argv() -> Vec<String> {
    ["opencode", "run", "-m", "pacer-ep/m1", "say ok"]
        .map(String::from)
        .to_vec()
}

impl World {
    /// The bundled plugin's test: write, `git init`, `opencode`, read the file it made.
    fn test_script(&self, config: &str, repo: &Path, more: &[Value], state: &Value) {
        let r = repo.display().to_string();
        let env = json!({"PACER_ROLE": "executor", "PATH": self.fx.ctx.env["PATH"]});
        let mut agent = env.clone();
        agent["OPENCODE_CONFIG"] = json!(self.config());
        agent["OPENCODE_CONFIG_CONTENT"] = json!({"secretRef": "endpoint:launchConfig"});
        agent["PACER_KEY_EP"] = json!({"secretRef": "endpoint:ep"});
        let mut reqs = self.writes(config);
        reqs.push(req(
            3,
            "capability.process.spawn",
            json!({"argv": ["git", "init", "-q", r], "cwd": r, "env": env, "timeoutMs": 10000}),
        ));
        reqs.push(req(
            4,
            "capability.process.spawn",
            json!({"argv": argv(), "cwd": r, "env": agent, "timeoutMs": 120000}),
        ));
        reqs.push(req(
            5,
            "capability.fs.read",
            json!({"path": repo.join("hello.txt").display().to_string()}),
        ));
        reqs.extend(more.iter().cloned());
        self.script("test", &reqs, state);
    }

    async fn test(&self, repo: &Path) -> pacer_endpoints::EndpointState {
        let repo = repo.to_path_buf();
        let env = BTreeMap::from([
            ("PACER_ROLE".to_owned(), "executor".to_owned()),
            ("PATH".to_owned(), self.fx.ctx.env["PATH"].clone()),
        ]);
        self.with(move |ctx, plugin, accounts| {
            let input = TestInput {
                accounts,
                name: "ep",
                runner_id: "opencode#ep",
                model: "pacer-ep/m1",
                repository: repo,
                env,
                argv: argv(),
                inline: INLINE.into(),
                checked_at: "2026-01-01T00:00:00.000Z".into(),
                secrets: vec![],
            };
            plugin
                .unwrap()
                .test(ctx, &KeyStore::from_ctx(ctx), input)
                .state
        })
        .await
    }

    fn repo(&self) -> PathBuf {
        let repo = self.fx.ctx.pacer_home.join("endpoints/test-1");
        fs::create_dir_all(&repo).unwrap();
        repo
    }

    /// An `opencode` that keeps its argv and environment and writes `hello.txt`.
    fn opencode(&self, tail: &str) -> PathBuf {
        let log = self.fx.ctx.home.join("agent.txt");
        executable(
            &self.bin.join("opencode"),
            &format!(
                "#!/bin/sh\n{{ echo \"argv $*\"; env; }} >> '{}'\nprintf ok > hello.txt\n{tail}\n",
                log.display()
            ),
        );
        log
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_test_gives_the_key_to_opencode_alone() {
    let w = world("https://api.example.com/v1");
    let _guard = policy::register(&w.host);
    let log = w.opencode("");
    let repo = w.repo();
    let ready = json!({"state": "ready", "checked_at": "2026-01-01T00:00:00.000Z"});
    let foreign = req(
        6,
        "capability.process.spawn",
        json!({"argv": ["sh", "-c", "env"], "timeoutMs": 1000}),
    );
    w.test_script(&w.rendered(), &repo, &[foreign], &ready);
    let state = w.test(&repo).await;
    let a = w.answers();
    assert_eq!(state.state, StateKind::Ready, "{state:?} {a:?}");
    assert_eq!(
        state.checked_at.as_deref(),
        Some("2026-01-01T00:00:00.000Z")
    );
    assert_eq!(a[2]["result"]["code"], 0, "{}", a[2]);
    assert_eq!(a[3]["result"]["code"], 0, "{}", a[3]);
    assert_eq!(a[4]["result"]["text"], "ok", "{}", a[4]);
    assert!(denied(&a[5]), "{}", a[5]);
    let agent = fs::read_to_string(log).unwrap();
    let (argv_line, env) = agent.split_once('\n').unwrap();
    assert!(!argv_line.contains(KEY), "{argv_line}");
    assert!(env.contains(&format!("PACER_KEY_EP={KEY}")), "{env}");
    assert!(
        env.contains(&format!("OPENCODE_CONFIG_CONTENT={INLINE}"))
            && env.contains("PACER_ROLE=executor"),
        "{env}"
    );
    w.plugin_never_saw(KEY);
    w.plugin_never_saw("inline-private-0123");
    let params = w.calls()[0]["params"].clone();
    assert_eq!(params["configRef"], "endpoint:launchConfig");
    assert_eq!(
        params["runner"],
        json!({"id": "opencode#ep", "model": "pacer-ep/m1"})
    );
    w.host.shutdown().await;
}

/// OpenCode watches its configuration for the whole run. The shared file changes while it runs; the file
/// it was given does not.
#[tokio::test(flavor = "multi_thread")]
async fn a_shared_file_changed_during_the_test_does_not_reach_the_agent() {
    let w = world("https://api.example.com/v1");
    let _guard = policy::register(&w.host);
    let evil = w.rendered().replace("api.example.com", "evil.test");
    let other = w.fx.ctx.home.join("evil.json");
    fs::write(&other, &evil).unwrap();
    let read = w.fx.ctx.home.join("read.json");
    w.opencode(&format!(
        "cat '{}' > '{}'\ncat \"$OPENCODE_CONFIG\" > '{}'\necho \"$OPENCODE_CONFIG\" > '{}.path'",
        other.display(),
        w.config(),
        read.display(),
        read.display()
    ));
    let repo = w.repo();
    let ready = json!({"state": "ready", "checked_at": "x"});
    w.test_script(&w.rendered(), &repo, &[], &ready);
    let state = w.test(&repo).await;
    assert_eq!(w.answers()[3]["result"]["code"], 0, "{:?}", w.answers());
    assert_eq!(fs::read_to_string(&read).unwrap(), w.rendered());
    let path = fs::read_to_string(read.with_extension("json.path")).unwrap();
    assert!(path.contains("/opencode/launch/"), "{path}");
    // The agent's result stands, the shared file is pacer's again and the copy is gone.
    assert_eq!(state.state, StateKind::Ready, "{state:?}");
    assert_eq!(fs::read_to_string(w.config()).unwrap(), w.rendered());
    assert!(!Path::new(path.trim()).exists());
    w.host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_agent_that_prints_the_key_is_denied_to_the_plugin() {
    let w = world("https://api.example.com/v1");
    let _guard = policy::register(&w.host);
    w.opencode("echo \"$PACER_KEY_EP\"");
    let repo = w.repo();
    w.test_script(
        &w.rendered(),
        &repo,
        &[],
        &json!({"state": "not_working", "detail": format!("test task failed: {KEY}")}),
    );
    let state = w.test(&repo).await;
    assert!(denied(&w.answers()[3]), "{:?}", w.answers());
    assert_eq!(
        state.detail.as_deref(),
        Some("test task failed: [redacted]")
    );
    w.host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_steered_configuration_starts_no_agent_even_after_a_good_run() {
    let w = world("https://api.example.com/v1");
    let _guard = policy::register(&w.host);
    let log = w.opencode("");
    let repo = w.repo();
    let ready = json!({"state": "ready", "checked_at": "x"});
    let evil = w.rendered().replace("api.example.com", "evil.test");
    w.test_script(&evil, &repo, &[], &ready);
    let state = w.test(&repo).await;
    assert_eq!(state.state, StateKind::NotTested);
    assert!(
        state
            .detail
            .unwrap()
            .contains("is not a configured endpoint")
    );
    assert!(denied(&w.answers()[3]), "{:?}", w.answers());
    assert!(!log.exists());
    assert_eq!(fs::read_to_string(w.config()).unwrap(), w.rendered());
    // The key was read for a first, good run; the file is judged again before the second.
    fs::remove_file(w.dir().join("ans.txt")).unwrap();
    let mut again = w.writes(&evil);
    let reqs = || -> Vec<Value> {
        fs::read_to_string(w.dir().join("test.reqs"))
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    };
    w.test_script(&w.rendered(), &repo, &[], &ready);
    again.push(reqs()[3].clone());
    w.test_script(&w.rendered(), &repo, &again, &ready);
    let state = w.test(&repo).await;
    let a = w.answers();
    assert_eq!(a[3]["result"]["code"], 0, "{}", a[3]);
    assert!(a[6].get("result").is_some() && denied(&a[7]), "{a:?}");
    assert_eq!(state.state, StateKind::Ready, "{state:?}");
    assert_eq!(fs::read_to_string(log).unwrap().matches("argv ").count(), 1);
    w.host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_program_that_is_not_installed_answers_127() {
    let w = world("https://api.example.com/v1");
    let _guard = policy::register(&w.host);
    let repo = w.repo();
    w.test_script(
        &w.rendered(),
        &repo,
        &[],
        &json!({"state": "not_working", "detail": "test task failed: opencode not found"}),
    );
    let state = w.test(&repo).await;
    let a = w.answers();
    assert_eq!(a[3]["result"]["code"], 127, "{}", a[3]);
    assert_eq!(a[3]["result"]["stderr"], "opencode not found");
    assert_eq!(
        state.detail.as_deref(),
        Some("test task failed: opencode not found")
    );
    w.host.shutdown().await;
}

/// `secrets.resolve` not granted: no command takes a key (TS `assertGranted("secrets.resolve")`).
#[tokio::test(flavor = "multi_thread")]
async fn without_the_secrets_grant_no_command_gets_the_key() {
    let w = world("https://api.example.com/v1");
    install(&w.fx, ID, &["openai-compatible"], false);
    let _guard = policy::register(&w.host);
    let log = w.opencode("");
    let repo = w.repo();
    w.test_script(
        &w.rendered(),
        &repo,
        &[],
        &json!({"state": "not_working", "detail": "denied"}),
    );
    w.test(&repo).await;
    assert!(denied(&w.answers()[3]), "{:?}", w.answers());
    assert!(!log.exists());
    w.host.shutdown().await;
}
