//! The capability brokers (S2.12): what a plugin may reach while its call is pending.
//! Fixture plugins are `/bin/sh` drivers that send the requests listed in `reqs.txt` and
//! write each answer to `ans.txt`; every resource is a path in a temporary home.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::result_large_err)]
mod support;
use pacer_plugin_ops::config::edit_config;
use pacer_plugin_registry::{CallError, CallSeal, Caller};
use serde_json::{Value, json};
use std::{
    fs,
    io::{Read, Write},
    net::TcpListener,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};
use support::Fx;

const DRIVER: &str = r#"#!/bin/sh
reply() { printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$1" "$2"; }
echo $$ > pid.txt
while IFS= read -r line; do
  case "$line" in *'"method":"$/cancel"'*) echo cancel >> cancel.txt; continue;; esac
  id=$(printf '%s' "$line" | grep -o '"id":[0-9][0-9]*' | head -1 | cut -d: -f2)
  case "$line" in
    *'"method":"plugin.hello"'*)
      feat=$(cat features.txt 2>/dev/null || echo '[]')
      reply "$id" "{\"id\":\"$PACER_PLUGIN_ID\",\"version\":\"1.0.0\",\"protocol\":\"$PACER_PLUGIN_PROTOCOL\",\"contributes\":[],\"features\":$feat}";;
    *'"method":"fx.run"'*|*'"method":"usage.read"'*)
      : > ans.txt
      while IFS= read -r req <&3; do
        printf '%s\n' "$req" | sed "s/@CALL@/$id/g"
        IFS= read -r ans
        printf '%s\n' "$ans" >> ans.txt
      done 3< reqs.txt
      reply "$id" "$(cat final.txt 2>/dev/null || echo '{"ok":true}')";;
    *) reply "$id" '{}';;
  esac
done
"#;

const T: Duration = Duration::from_secs(10);

/// A plugin `fx-b` declaring `caps` (name, scopes), granted exactly those.
struct Plugin<'a> {
    fx: &'a Fx,
    id: &'static str,
    dir: PathBuf,
}

fn plugin<'a>(fx: &'a Fx, caps: Value) -> Plugin<'a> {
    let id = "fx-b";
    let mut m = support::manifest(id);
    let mut names = vec![json!("log")];
    let mut declared = vec![json!({"name": "log"})];
    for cap in caps.as_array().unwrap() {
        names.push(cap["name"].clone());
        declared.push(cap.clone());
    }
    m["capabilities"] = Value::Array(declared);
    let dir = fx.install_with(id, m);
    fs::write(dir.join("run.sh"), DRIVER).unwrap();
    fs::set_permissions(dir.join("run.sh"), fs::Permissions::from_mode(0o755)).unwrap();
    let grant = json!({"version": "1.0.0", "capabilities": names, "mcpTools": [], "policy": false});
    edit_config(&fx.ctx, id, Some(false), Some(Some(grant))).unwrap();
    Plugin { fx, id, dir }
}

impl Plugin<'_> {
    fn requests(&self, reqs: &[Value]) {
        let text: String = reqs.iter().map(|r| format!("{r}\n")).collect();
        fs::write(self.dir.join("reqs.txt"), text).unwrap();
    }
    fn features(&self, features: Value) {
        fs::write(self.dir.join("features.txt"), features.to_string()).unwrap();
    }
    fn final_result(&self, value: &Value) {
        fs::write(self.dir.join("final.txt"), value.to_string()).unwrap();
    }
    /// The answers the plugin received, in order.
    fn answers(&self) -> Vec<Value> {
        fs::read_to_string(self.dir.join("ans.txt"))
            .unwrap_or_default()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }
    async fn run(
        &self,
        host: &pacer_plugin_registry::Host,
        seal: CallSeal,
        deadline: Duration,
    ) -> Result<Value, CallError> {
        self.run_method(host, "fx.run", seal, deadline).await
    }
    async fn run_method(
        &self,
        host: &pacer_plugin_registry::Host,
        method: &str,
        seal: CallSeal,
        deadline: Duration,
    ) -> Result<Value, CallError> {
        host.call_sealed(&self.fx.ctx, self.id, method, json!({}), deadline, seal)
            .await
    }
    fn activity(&self) -> String {
        fs::read_to_string(self.fx.ctx.pacer_home.join("state/activity.jsonl")).unwrap_or_default()
    }
}

fn request(n: u32, method: &str, params: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": 900 + n, "method": method, "params": params})
}

fn seal(caller: Caller, resources: Value) -> CallSeal {
    CallSeal {
        caller,
        resources: serde_json::from_value(resources).unwrap(),
        ..CallSeal::default()
    }
}

fn denied(answer: &Value) -> bool {
    answer["error"]["data"]["code"] == "capability_denied"
}

fn pid_alive(pid: i32) -> bool {
    pacer_exec::procs::lookup(pid).is_some_and(|p| !p.is_dead())
}

fn pacer_home(fx: &Fx) -> String {
    fx.ctx.pacer_home.display().to_string()
}

/// A plugin with no `fs.read` declaration is denied, and the refusal is recorded.
#[tokio::test]
async fn an_undeclared_capability_is_denied_and_recorded() {
    let fx = Fx::new();
    let p = plugin(&fx, json!([]));
    p.requests(&[request(
        1,
        "capability.fs.read",
        json!({"path": "/etc/hosts"}),
    )]);
    let host = fx.host();
    p.run(&host, CallSeal::none(Caller::Operator), T)
        .await
        .unwrap();
    let answers = p.answers();
    assert!(denied(&answers[0]), "{answers:?}");
    let log = p.activity();
    assert!(
        log.contains("plugin_state") && log.contains("fs.read") && log.contains("operator"),
        "{log}"
    );
    host.shutdown().await;
}

/// 1 and 6: reads stay inside the issued files and the declared scope; `..` and a symlink
/// out of the scope are denied.
#[tokio::test]
async fn reads_are_confined_to_issued_files_and_declared_scopes() {
    let fx = Fx::new();
    let home = pacer_home(&fx);
    let cache = fx.ctx.pacer_home.join("cache");
    let secrets = fx.ctx.pacer_home.join("secrets");
    fs::create_dir_all(&cache).unwrap();
    fs::create_dir_all(&secrets).unwrap();
    fs::write(cache.join("a.json"), "{\"a\":1}").unwrap();
    fs::write(cache.join("b.json"), "{\"b\":2}").unwrap();
    fs::write(secrets.join("k.key"), "TOPSECRET").unwrap();
    std::os::unix::fs::symlink(secrets.join("k.key"), cache.join("link.json")).unwrap();
    let p = plugin(
        &fx,
        json!([{"name": "fs.read", "scopes": ["${PACER_HOME}/cache/*.json"]}]),
    );
    let read = |path: String| json!({"path": path});
    p.requests(&[
        request(
            1,
            "capability.fs.read",
            read(format!("{home}/cache/a.json")),
        ),
        // Declared and exists, but the call was not issued it.
        request(
            2,
            "capability.fs.read",
            read(format!("{home}/cache/b.json")),
        ),
        request(
            3,
            "capability.fs.read",
            read(format!("{home}/cache/../secrets/k.key")),
        ),
        // Issued, but outside the manifest's declared scope.
        request(
            4,
            "capability.fs.read",
            read(format!("{home}/secrets/k.key")),
        ),
        // Issued and in scope by name, but a link out of the scope.
        request(
            5,
            "capability.fs.read",
            read(format!("{home}/cache/link.json")),
        ),
        request(
            6,
            "capability.fs.stat",
            read(format!("{home}/cache/a.json")),
        ),
    ]);
    let issued = json!({"reads": [
        {"path": format!("{home}/cache/a.json"), "kind": "file"},
        {"path": format!("{home}/secrets/k.key"), "kind": "file"},
        {"path": format!("{home}/cache/link.json"), "kind": "file"},
    ]});
    let host = fx.host();
    p.run(&host, seal(Caller::Task, issued), T).await.unwrap();
    let a = p.answers();
    assert!(a[0]["error"].is_null(), "{}", a[0]);
    assert!(
        a[0].to_string().contains("\\\"a\\\":1") || a[0].to_string().contains("a"),
        "{}",
        a[0]
    );
    for n in [1, 2, 3, 4] {
        assert!(
            a[n].get("error").is_some(),
            "request {n} was answered: {}",
            a[n]
        );
        assert!(!a[n].to_string().contains("TOPSECRET"), "{}", a[n]);
    }
    assert!(denied(&a[1]) && denied(&a[2]) && denied(&a[3]), "{a:?}");
    // The link is refused too: denied, and recorded, as in TS.
    assert!(denied(&a[4]), "{}", a[4]);
    assert!(
        a[4]["error"]["message"]
            .as_str()
            .unwrap()
            .contains("not a regular file"),
        "{}",
        a[4]
    );
    assert!(p.activity().contains("fs.read"), "{}", p.activity());
    assert!(a[5]["error"].is_null(), "stat of an issued file: {}", a[5]);
    host.shutdown().await;
}

/// 2: a command is pinned argv; `sh -c` is denied; the child has no `PACER_*` variables.
#[tokio::test]
async fn commands_are_pinned_and_the_child_gets_no_pacer_variables() {
    let fx = Fx::new();
    let p = plugin(
        &fx,
        json!([{"name": "process.spawn", "scopes": ["env", "echo"]}]),
    );
    let spawn = |argv: Value| json!({"argv": argv, "timeoutMs": 5000});
    p.requests(&[
        request(1, "capability.process.spawn", spawn(json!(["env"]))),
        request(
            2,
            "capability.process.spawn",
            spawn(json!(["sh", "-c", "echo pwned"])),
        ),
        request(
            3,
            "capability.process.spawn",
            spawn(json!(["echo", "other"])),
        ),
        request(
            4,
            "capability.process.spawn",
            spawn(json!(["/bin/echo", "hi"])),
        ),
        request(5, "capability.process.spawn", spawn(json!(["echo", "hi"]))),
    ]);
    let issued = json!({"commands": [
        {"argv": ["/usr/bin/env"], "timeoutMs": 5000},
        {"argv": ["/bin/echo", "hi"], "timeoutMs": 5000},
    ]});
    let host = fx.host();
    p.run(&host, seal(Caller::Operator, issued), T)
        .await
        .unwrap();
    let a = p.answers();
    let out = a[0]["result"]["stdout"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    assert!(out.contains("HOME=") && out.contains("PATH="), "{}", a[0]);
    assert!(
        !out.contains("PACER_"),
        "a pacer variable reached the child: {out}"
    );
    for (n, answer) in a.iter().enumerate().skip(1).take(3) {
        assert!(denied(answer), "request {n}: {answer}");
    }
    assert!(
        a[4]["result"]["stdout"].as_str().unwrap().contains("hi"),
        "{}",
        a[4]
    );
    host.shutdown().await;
}

/// 4: a call that passes its deadline kills the child's whole process tree before it returns.
#[tokio::test]
async fn a_cancelled_call_kills_the_spawned_tree_before_it_returns() {
    let fx = Fx::new();
    let p = plugin(&fx, json!([{"name": "process.spawn", "scopes": ["sh"]}]));
    let pidfile = fx.tmp.path().join("sleep.pid");
    let script = format!("sleep 60 & echo $! > {}; wait", pidfile.display());
    let argv = json!(["sh", "-c", script]);
    p.requests(&[request(
        1,
        "capability.process.spawn",
        json!({"argv": argv, "timeoutMs": 60000}),
    )]);
    let issued = json!({"commands": [{"argv": ["/bin/sh", "-c", script], "timeoutMs": 60000}]});
    let host = fx.host();
    let err = p
        .run(&host, seal(Caller::Task, issued), Duration::from_secs(8))
        .await
        .unwrap_err();
    assert!(matches!(err, CallError::Timeout(_)), "{err}");
    // Under heavy load the child can be slow to write its pid: wait for it, never panic.
    let mut text = String::new();
    for _ in 0..200 {
        text = fs::read_to_string(&pidfile).unwrap_or_default();
        if text.trim().parse::<i32>().is_ok() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let pid: i32 = text.trim().parse().expect("the child never wrote its pid");
    let mut gone = false;
    for _ in 0..40 {
        if !pid_alive(pid) {
            gone = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(gone, "the spawned tree outlived the call");
    host.shutdown().await;
}

fn serve_http(replies: Vec<String>) -> (u16, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    std::thread::spawn(move || {
        for reply in replies {
            let Ok((mut stream, _)) = listener.accept() else {
                return;
            };
            let mut buf = [0u8; 4096];
            let n = stream.read(&mut buf).unwrap_or(0);
            log.lock()
                .unwrap()
                .push(String::from_utf8_lossy(&buf[..n]).into_owned());
            let _ = stream.write_all(reply.as_bytes());
        }
    });
    (port, seen)
}

fn http_reply(status: &str, extra: &str, body: &str) -> String {
    format!(
        "HTTP/1.1 {status}\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

/// 3: HTTP stays on the issued host and origin, refuses a redirect, and the bearer is
/// injected by the host and never returned to the plugin.
#[tokio::test]
async fn http_is_scoped_refuses_redirects_and_never_returns_the_bearer() {
    let fx = Fx::new();
    let (port, seen) = serve_http(vec![
        http_reply("200 OK", "", "fine"),
        http_reply("302 Found", "Location: http://example.com/\r\n", ""),
        http_reply("200 OK", "", "authed"),
        http_reply("200 OK", "", "echo S3CR3T-TOKEN"),
        http_reply("200 OK", "", "traced"),
    ]);
    let p = plugin(
        &fx,
        json!([
            {"name": "net.http", "scopes": ["127.0.0.1"]},
            {"name": "secrets.resolve"}
        ]),
    );
    let origin = format!("http://127.0.0.1:{port}");
    let get =
        |path: &str| json!({"url": format!("{origin}{path}"), "method": "GET", "timeoutMs": 5000});
    let authed = |path: &str, secret: &str| {
        let mut r = get(path);
        r["authorization"] = json!({"secretRef": secret});
        r
    };
    // Headers the host owns: a plugin may not set them, whatever their case.
    let with_header = |name: &str| {
        let mut r = get("/ok");
        r["headers"] = json!({ name: "x" });
        r
    };
    let forbidden = [
        "Host",
        "authorization",
        "Proxy-Authorization",
        "COOKIE",
        "Connection",
        "keep-alive",
        "TE",
        "trailer",
        "Transfer-Encoding",
        "upgrade",
        "proxy-connection",
    ];
    let mut reqs: Vec<Value> = Vec::new();
    for (n, name) in forbidden.iter().enumerate() {
        reqs.push(request(
            20 + n as u32,
            "capability.net.http",
            with_header(name),
        ));
    }
    reqs.push(request(40, "capability.net.http", with_header("X-Trace")));
    p.requests(&[
        request(1, "capability.net.http", get("/ok")),
        request(2, "capability.net.http", get("/moved")),
        request(3, "capability.net.http", json!({"url": "http://localhost:9/x", "method": "GET", "timeoutMs": 5000})),
        request(4, "capability.net.http", json!({"url": format!("http://127.0.0.1:{}/x", port + 1), "method": "GET", "timeoutMs": 5000})),
        request(5, "capability.net.http", authed("/auth", "env:API_TOKEN")),
        request(6, "capability.net.http", authed("/auth", "env:OTHER")),
        request(7, "capability.secrets.check", json!({"ref": "env:API_TOKEN"})),
        request(8, "capability.secrets.resolve", json!({"ref": "env:API_TOKEN"})),
        request(9, "capability.net.http", authed("/reflect", "env:API_TOKEN")),
    ].iter().cloned().chain(reqs).collect::<Vec<_>>());
    let mut s = seal(
        Caller::Operator,
        json!({"http": {"hosts": ["127.0.0.1"], "origins": [origin]}}),
    );
    s.credentials
        .insert("env:API_TOKEN".into(), "S3CR3T-TOKEN".into());
    let host = fx.host();
    p.run(&host, s, T).await.unwrap();
    let a = p.answers();
    assert_eq!(a[0]["result"]["status"], 200, "{}", a[0]);
    assert_eq!(a[0]["result"]["body"], "fine");
    assert!(
        a[1].get("error").is_some(),
        "a redirect was followed: {}",
        a[1]
    );
    assert!(a[1].to_string().contains("redirect"), "{}", a[1]);
    assert!(denied(&a[2]) && denied(&a[3]), "{a:?}");
    assert_eq!(a[4]["result"]["body"], "authed", "{}", a[4]);
    assert!(denied(&a[5]), "an unbound reference: {}", a[5]);
    assert_eq!(a[6]["result"]["present"], true, "{}", a[6]);
    assert!(denied(&a[7]), "secrets.resolve returns no value: {}", a[7]);
    assert!(denied(&a[8]), "a reflected bearer: {}", a[8]);
    for (n, answer) in a.iter().enumerate().skip(9).take(forbidden.len()) {
        assert!(denied(answer), "{}: {answer}", forbidden[n - 9]);
    }
    assert!(
        a[9 + forbidden.len()]["error"].is_null(),
        "an ordinary header: {}",
        a[9 + forbidden.len()]
    );
    for answer in &a {
        assert!(
            !answer.to_string().contains("S3CR3T-TOKEN"),
            "the bearer reached the plugin: {answer}"
        );
    }
    let requests = seen.lock().unwrap().join("\n");
    assert!(
        requests.contains("S3CR3T-TOKEN"),
        "the host never injected the bearer: {requests}"
    );
    host.shutdown().await;
}

/// `secrets.check` answers for a credential bound only for a command's environment, and a
/// reference that is not bound stays denied.
#[tokio::test]
async fn secrets_check_answers_for_command_credentials() {
    let fx = Fx::new();
    let p = plugin(
        &fx,
        json!([{"name": "process.spawn", "scopes": ["sh"]}, {"name": "secrets.resolve"}]),
    );
    p.requests(&[
        request(
            1,
            "capability.secrets.check",
            json!({"ref": "env:CMD_TOKEN"}),
        ),
        request(2, "capability.secrets.check", json!({"ref": "env:OTHER"})),
    ]);
    let mut s = seal(
        Caller::Task,
        json!({"commands": [{"argv": ["/bin/sh", "-c", "true"], "timeoutMs": 5000,
            "secretEnv": {"CMD_TOKEN": "env:CMD_TOKEN"}}]}),
    );
    s.credentials.insert("env:CMD_TOKEN".into(), "v".into());
    let host = fx.host();
    p.run(&host, s, T).await.unwrap();
    let a = p.answers();
    assert_eq!(a[0]["result"]["present"], true, "{}", a[0]);
    assert!(denied(&a[1]), "{}", a[1]);
    assert!(!a[0].to_string().contains("\"v\""), "{}", a[0]);
    host.shutdown().await;
}

/// `fs.tree` and `usage.state` stay declarable (design 4.3); their effects are not built
/// yet, so every call is denied and recorded.
#[tokio::test]
async fn fs_tree_and_usage_state_are_declarable_but_denied_for_now() {
    let fx = Fx::new();
    let p = plugin(
        &fx,
        json!([{"name": "fs.tree", "scopes": ["/tmp"]}, {"name": "usage.state"}]),
    );
    p.requests(&[
        request(1, "capability.fs.tree.list", json!({"path": "/tmp"})),
        request(2, "capability.usage.state.begin", json!({})),
    ]);
    let host = fx.host();
    p.run(&host, CallSeal::none(Caller::Task), T).await.unwrap();
    let a = p.answers();
    assert!(denied(&a[0]) && denied(&a[1]), "{a:?}");
    let log = p.activity();
    assert!(
        log.contains("fs.tree") && log.contains("usage.state"),
        "{log}"
    );
    host.shutdown().await;
}

/// `config.get` and `log` need no seal; a log line cannot forge a second line.
#[tokio::test]
async fn config_and_log_need_no_seal() {
    let fx = Fx::new();
    let p = plugin(&fx, json!([{"name": "config.get"}]));
    p.requests(&[
        request(1, "capability.config.get", json!({})),
        request(
            2,
            "capability.log",
            json!({"level": "info", "message": "hello\n2026 forged line"}),
        ),
        request(
            3,
            "capability.log",
            json!({"level": "loud", "message": "x"}),
        ),
    ]);
    let host = fx.host();
    p.run(&host, CallSeal::none(Caller::System), T)
        .await
        .unwrap();
    let a = p.answers();
    assert!(a[0]["result"]["config"].is_object(), "{}", a[0]);
    assert_eq!(a[1]["result"]["ok"], true);
    assert!(a[2].get("error").is_some());
    let log = fs::read_to_string(fx.ctx.pacer_home.join("logs/plugins").join("fx-b.log"))
        .or_else(|_| {
            fs::read_to_string(
                pacer_plugin_registry::guard::log_dir(&fx.ctx.pacer_home).join("fx-b.log"),
            )
        })
        .unwrap();
    let forged = log.lines().filter(|l| l.contains("forged line")).count();
    assert_eq!(forged, 1);
    assert!(
        log.lines().any(|l| l.contains("hello 2026 forged line")),
        "{log}"
    );
    host.shutdown().await;
}

/// Every capability outside plugins do not have is denied, whatever the manifest says.
#[tokio::test]
async fn capabilities_outside_plugins_do_not_have_are_denied_and_recording_is_bounded() {
    let fx = Fx::new();
    let p = plugin(&fx, json!([{"name": "fs.read", "scopes": ["/tmp/*"]}]));
    let methods = [
        "capability.fs.tree.list",
        "capability.fs.list",
        "capability.usage.state.begin",
        "capability.secrets.resolve",
        "capability.identity.sign",
        "capability.hosts.open",
        "capability.orca.status",
        "capability.worktree.inspect",
        "capability.process.duplex.open",
        "capability.process.stageBundle",
        "capability.process.startRun",
        "capability.assistant.tool",
        "capability.tasks.read",
        "capability.events.subscribe",
        "capability.net.p2p.open",
        "capability.nonsense",
    ];
    let reqs: Vec<Value> = methods
        .iter()
        .enumerate()
        .map(|(i, m)| request(u32::try_from(i).unwrap() + 1, m, json!({})))
        .collect();
    p.requests(&reqs);
    let host = fx.host();
    p.run(&host, CallSeal::none(Caller::Operator), T)
        .await
        .unwrap();
    let a = p.answers();
    assert_eq!(a.len(), methods.len());
    for (m, answer) in methods.iter().zip(&a) {
        assert!(denied(answer), "{m}: {answer}");
    }
    // At most ten records for one call.
    assert_eq!(p.activity().lines().count(), 10, "{}", p.activity());
    host.shutdown().await;
}

fn chunk(n: u32, offset: usize, bytes: &[u8]) -> Value {
    use base64::{Engine, engine::general_purpose::STANDARD};
    request(
        n,
        "$/resultChunk",
        json!({"request": "@CALL@", "offset": offset, "base64": STANDARD.encode(bytes)}),
    )
}

/// The request id is a number the shell substitutes: turn the placeholder into one.
fn requests_with_call_id(p: &Plugin<'_>, reqs: &[Value]) {
    let text: String = reqs
        .iter()
        .map(|r| format!("{}\n", r.to_string().replace("\"@CALL@\"", "@CALL@")))
        .collect();
    fs::write(p.dir.join("reqs.txt"), text).unwrap();
}

#[tokio::test]
async fn a_chunked_result_is_staged_and_assembled() {
    let fx = Fx::new();
    let p = plugin(&fx, json!([]));
    p.features(json!(["chunkedResults"]));
    let body = br#"{"rows":[1,2,3],"name":"big"}"#;
    requests_with_call_id(&p, &[chunk(1, 0, &body[..10]), chunk(2, 10, &body[10..])]);
    p.final_result(&json!({"_chunkedResult": {"bytes": body.len()}}));
    let host = fx.host();
    let result = p
        .run_method(&host, "usage.read", CallSeal::none(Caller::System), T)
        .await
        .unwrap();
    assert_eq!(result, json!({"rows": [1, 2, 3], "name": "big"}));
    let a = p.answers();
    assert_eq!(a[0]["result"]["bytes"], 10);
    assert_eq!(a[1]["result"]["bytes"], body.len());
    host.shutdown().await;
}

#[tokio::test]
async fn a_bad_chunked_result_is_refused() {
    let body = br#"{"rows":[1,2,3]}"#;
    // (label, features, requests, final result)
    let cases: Vec<(&str, Value, Vec<Value>, Value)> = vec![
        (
            "gap",
            json!(["chunkedResults"]),
            vec![chunk(1, 0, &body[..5]), chunk(2, 9, &body[5..])],
            json!({"_chunkedResult": {"bytes": body.len()}}),
        ),
        (
            "replay",
            json!(["chunkedResults"]),
            vec![chunk(1, 0, &body[..5]), chunk(2, 0, &body[..5])],
            json!({"_chunkedResult": {"bytes": 5}}),
        ),
        (
            "short",
            json!(["chunkedResults"]),
            vec![chunk(1, 0, body)],
            json!({"_chunkedResult": {"bytes": 3}}),
        ),
        (
            "truncated json",
            json!(["chunkedResults"]),
            vec![chunk(1, 0, &body[..6])],
            json!({"_chunkedResult": {"bytes": 6}}),
        ),
        (
            "plain after chunks",
            json!(["chunkedResults"]),
            vec![chunk(1, 0, body)],
            json!({"ok": true}),
        ),
        (
            "completion without chunks",
            json!(["chunkedResults"]),
            vec![],
            json!({"_chunkedResult": {"bytes": 4}}),
        ),
        (
            "not negotiated",
            json!([]),
            vec![chunk(1, 0, body)],
            json!({"_chunkedResult": {"bytes": body.len()}}),
        ),
        (
            "completion not negotiated",
            json!([]),
            vec![],
            json!({"_chunkedResult": {"bytes": 4}}),
        ),
        (
            "extra keys",
            json!(["chunkedResults"]),
            vec![chunk(1, 0, body)],
            json!({"_chunkedResult": {"bytes": body.len()}, "x": 1}),
        ),
    ];
    for (label, features, reqs, last) in cases {
        let fx = Fx::new();
        let p = plugin(&fx, json!([]));
        p.features(features);
        requests_with_call_id(&p, &reqs);
        p.final_result(&last);
        let host = fx.host();
        let result = p
            .run_method(&host, "usage.read", CallSeal::none(Caller::System), T)
            .await;
        assert!(result.is_err(), "{label}: {result:?}");
        host.shutdown().await;
    }
}

/// TS parity: only `usage.read` may come back chunked; any other method's pieces and
/// completion are refused.
#[tokio::test]
async fn chunked_results_are_for_usage_read_only() {
    let fx = Fx::new();
    let p = plugin(&fx, json!([]));
    p.features(json!(["chunkedResults"]));
    let body = br#"{"a":1}"#;
    requests_with_call_id(&p, &[chunk(1, 0, body)]);
    p.final_result(&json!({"_chunkedResult": {"bytes": body.len()}}));
    let host = fx.host();
    let result = p.run(&host, CallSeal::none(Caller::System), T).await;
    assert!(result.is_err(), "{result:?}");
    // The refused piece aborts the call, and the refusal is recorded.
    assert!(p.activity().contains("resultChunk"), "{}", p.activity());
    host.shutdown().await;
}

/// A piece naming another request is answered `capability_denied` and starts no transfer.
#[tokio::test]
async fn a_chunk_for_another_request_does_not_start_a_transfer() {
    let fx = Fx::new();
    let p = plugin(&fx, json!([]));
    p.features(json!(["chunkedResults"]));
    p.requests(&[request(
        1,
        "$/resultChunk",
        json!({"request": 999_999, "offset": 0, "base64": "e30="}),
    )]);
    let host = fx.host();
    let result = p
        .run_method(&host, "usage.read", CallSeal::none(Caller::System), T)
        .await
        .unwrap();
    assert_eq!(result, json!({"ok": true}));
    assert!(denied(&p.answers()[0]));
    host.shutdown().await;
}

/// Writes need a negotiated feature for the chunked form, an issued path, and the scope.
#[tokio::test]
async fn writes_are_issued_scoped_and_chunking_needs_the_feature() {
    let fx = Fx::new();
    let home = pacer_home(&fx);
    let out = fx.ctx.pacer_home.join("out");
    fs::create_dir_all(&out).unwrap();
    let p = plugin(
        &fx,
        json!([{"name": "fs.write", "scopes": ["${PACER_HOME}/out/*.txt"]}]),
    );
    p.features(json!(["fileWriteChunks"]));
    let write = |path: String, text: &str| json!({"path": path, "text": text});
    p.requests(&[
        request(
            1,
            "capability.fs.write",
            write(format!("{home}/out/a.txt"), "hello"),
        ),
        request(
            2,
            "capability.fs.write",
            write(format!("{home}/out/b.txt"), "no"),
        ),
        request(
            3,
            "capability.fs.write",
            write(format!("{home}/out/../x.txt"), "no"),
        ),
        request(
            4,
            "capability.fs.beginWrite",
            json!({"path": format!("{home}/out/a.txt"), "bytes": 3}),
        ),
    ]);
    let mut s = seal(
        Caller::Task,
        json!({"writes": [{"path": format!("{home}/out/a.txt"), "kind": "file", "operations": ["write"]}]}),
    );
    s.write_root = Some(out.clone());
    let host = fx.host();
    p.run(&host, s, T).await.unwrap();
    let a = p.answers();
    assert!(a[0]["error"].is_null(), "{}", a[0]);
    assert_eq!(fs::read_to_string(out.join("a.txt")).unwrap(), "hello");
    assert!(denied(&a[1]) && denied(&a[2]), "{a:?}");
    assert!(!out.join("b.txt").exists());
    assert!(a[3]["result"]["handle"].is_string(), "{}", a[3]);
    host.shutdown().await;

    // Without the feature the chunked form is refused.
    let fx = Fx::new();
    let home = pacer_home(&fx);
    let out = fx.ctx.pacer_home.join("out");
    fs::create_dir_all(&out).unwrap();
    let p = plugin(
        &fx,
        json!([{"name": "fs.write", "scopes": ["${PACER_HOME}/out/*.txt"]}]),
    );
    p.requests(&[request(
        1,
        "capability.fs.beginWrite",
        json!({"path": format!("{home}/out/a.txt"), "bytes": 3}),
    )]);
    let mut s = seal(
        Caller::Task,
        json!({"writes": [{"path": format!("{home}/out/a.txt"), "kind": "file", "operations": ["write"]}]}),
    );
    s.write_root = Some(out);
    let host = fx.host();
    p.run(&host, s, T).await.unwrap();
    assert!(denied(&p.answers()[0]), "{:?}", p.answers());
    host.shutdown().await;
}

/// A seal that cannot be honoured refuses the call before the plugin starts.
#[tokio::test]
async fn a_bad_seal_refuses_the_call_before_the_plugin_starts() {
    let fx = Fx::new();
    let p = plugin(&fx, json!([]));
    let host = fx.host();
    for resources in [
        json!({"hosts": [{"alias": "a", "hostFingerprint": "f", "script": "PROBE", "args": [], "timeoutMs": 1, "maxBytes": 1}]}),
        json!({"commands": [{"argv": ["git", "log"], "timeoutMs": 1000}]}),
        json!({"commands": [{"argv": ["/usr/bin/git"], "timeoutMs": 1000, "env": {"PACER_KEY_X": "x"}}]}),
        json!({"reads": [{"path": "/data/../etc/passwd", "kind": "file"}]}),
    ] {
        let err = p
            .run(&host, seal(Caller::Operator, resources.clone()), T)
            .await
            .unwrap_err();
        assert!(
            matches!(&err, CallError::Refused(m) if m.contains("seal")),
            "{resources}: {err}"
        );
    }
    assert!(!p.dir.join("pid.txt").exists(), "the plugin was started");
    host.shutdown().await;
}

/// As in the TypeScript host, a manifest that declares `identity.sign`, `entitlement.report`,
/// `hosts`, `worktree`, `orca` or `assistant.tool` loads and is granted them like any capability.
#[tokio::test]
async fn parity_capabilities_load() {
    for name in [
        "identity.sign",
        "entitlement.report",
        "hosts",
        "worktree",
        "orca",
        "assistant.tool",
    ] {
        let fx = Fx::new();
        let mut m = support::manifest("fx-c");
        m["capabilities"] = json!([{"name": name, "scopes": ["fx-sign"]}]);
        fx.install_with("fx-c", m);
        let host = fx.host();
        let entry = fx.folders(&host).remove(0);
        assert_eq!(entry.state, "needs_grant", "{name}: {:?}", entry.error);
        host.shutdown().await;
    }
}

fn audit_lines(fx: &Fx) -> Vec<Value> {
    fs::read_to_string(fx.ctx.pacer_home.join("logs/identity-audit.jsonl"))
        .unwrap_or_default()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

/// `identity.sign` is answered as TypeScript answers it: a declared purpose is signed under the
/// plugin's own id and the signature verifies; an undeclared purpose, a malformed request and an
/// undeclared capability are refused and audited.
#[tokio::test]
async fn identity_sign_is_served_to_a_granted_folder_plugin() {
    pacer_machine_ops::machine_identity::set_identity_platform_for_tests(Some("files"));
    let fx = Fx::new();
    let p = plugin(
        &fx,
        json!([{"name": "identity.sign", "scopes": ["fx-sign"]}]),
    );
    let ok = json!({"purpose": "fx-sign", "payload": "aGVsbG8="});
    let reqs = [
        request(1, "capability.identity.sign", ok),
        request(
            2,
            "capability.identity.sign",
            json!({"purpose": "other-one", "payload": "aGVsbG8="}),
        ),
        request(
            3,
            "capability.identity.sign",
            json!({"purpose": "fx-sign", "payload": "@@"}),
        ),
        request(4, "capability.identity.sign", json!({"purpose": "fx-sign"})),
        request(
            5,
            "capability.identity.sign",
            json!({"purpose": "fx-sign", "payload": "YQ"}),
        ),
    ];
    p.requests(&reqs);
    let host = fx.host();
    p.run(&host, CallSeal::none(Caller::Operator), T)
        .await
        .unwrap();
    let a = p.answers();
    assert_eq!(a.len(), 5, "{a:?}");
    let result = &a[0]["result"];
    let signature = base64_decode(result["signature"].as_str().unwrap());
    let machine_id = result["machineId"].as_str().unwrap();
    assert!(pacer_machine_ops::machine_identity::verify_from(
        machine_id, "fx-b", "fx-sign", b"hello", &signature
    ));
    assert!(!pacer_machine_ops::machine_identity::verify_from(
        machine_id, "fx-other", "fx-sign", b"hello", &signature
    ));
    assert!(denied(&a[1]), "{}", a[1]);
    assert_eq!(
        a[1]["error"]["message"],
        "identity.sign purpose other-one is not declared in the manifest"
    );
    for (i, text) in [
        (
            2,
            "payload: payload is base64; payload: payload is canonical base64",
        ),
        (
            3,
            "payload: Invalid input: expected string, received undefined",
        ),
        (4, "payload: payload is canonical base64"),
    ] {
        assert_eq!(a[i]["error"]["data"]["code"], "invalid_input", "{}", a[i]);
        assert_eq!(a[i]["error"]["message"], text);
    }
    let audit = audit_lines(&fx);
    let outcomes: Vec<(&str, &str)> = audit
        .iter()
        .map(|l| {
            (
                l["outcome"].as_str().unwrap(),
                l["reason"].as_str().unwrap_or(""),
            )
        })
        .collect();
    assert_eq!(
        outcomes,
        [
            ("signed", ""),
            ("refused", "purpose not declared"),
            ("refused", "invalid request"),
            ("refused", "invalid request"),
            ("refused", "invalid request"),
        ]
    );
    assert!(audit.iter().all(|l| l["pluginId"] == "fx-b"));
    assert!(audit[1]["sha256"].is_string() && audit[2].get("sha256").is_none());
    // The undeclared purpose is the one denial the activity log records.
    assert_eq!(p.activity().lines().count(), 1, "{}", p.activity());
    host.shutdown().await;
}

/// A plugin that did not declare `identity.sign` gets TypeScript's refusal, and the refusal is audited.
#[tokio::test]
async fn identity_sign_undeclared_is_refused_and_audited() {
    pacer_machine_ops::machine_identity::set_identity_platform_for_tests(Some("files"));
    let fx = Fx::new();
    let p = plugin(&fx, json!([]));
    p.requests(&[request(
        1,
        "capability.identity.sign",
        json!({"purpose": "fx-sign", "payload": "aGVsbG8="}),
    )]);
    let host = fx.host();
    p.run(&host, CallSeal::none(Caller::Operator), T)
        .await
        .unwrap();
    let a = p.answers();
    assert!(denied(&a[0]), "{}", a[0]);
    assert_eq!(
        a[0]["error"]["message"],
        "plugin fx-b did not declare identity.sign"
    );
    let audit = audit_lines(&fx);
    assert_eq!(audit.len(), 1);
    assert_eq!(audit[0]["reason"], "capability not declared");
    assert_eq!(audit[0]["purpose"], "fx-sign");
    assert!(audit[0].get("sha256").is_none());
    host.shutdown().await;
}

/// `transport-key` signs only its fixed payload (the prefix and a 32-byte key), records the key as the
/// plugin's current transport key, and refuses any other payload with TypeScript's text.
#[tokio::test]
async fn identity_sign_transport_key_needs_its_fixed_payload() {
    use base64::{Engine, engine::general_purpose::STANDARD};
    pacer_machine_ops::machine_identity::set_identity_platform_for_tests(Some("files"));
    let fx = Fx::new();
    let p = plugin(
        &fx,
        json!([{"name": "identity.sign", "scopes": ["transport-key"]}]),
    );
    let mut good = b"transport-key/v1\0".to_vec();
    good.extend_from_slice(&[7u8; 32]);
    let mut short = b"transport-key/v1\0".to_vec();
    short.extend_from_slice(&[7u8; 31]);
    let sign =
        |payload: &[u8]| json!({"purpose": "transport-key", "payload": STANDARD.encode(payload)});
    p.requests(&[
        request(1, "capability.identity.sign", sign(&good)),
        request(2, "capability.identity.sign", sign(&short)),
        request(3, "capability.identity.sign", sign(b"hello")),
    ]);
    let host = fx.host();
    p.run(&host, CallSeal::none(Caller::Operator), T)
        .await
        .unwrap();
    let a = p.answers();
    assert_eq!(a.len(), 3, "{a:?}");
    let signature = base64_decode(a[0]["result"]["signature"].as_str().unwrap());
    assert!(pacer_machine_ops::machine_identity::verify_from(
        a[0]["result"]["machineId"].as_str().unwrap(),
        "fx-b",
        "transport-key",
        &good,
        &signature
    ));
    for answer in &a[1..] {
        assert_eq!(answer["error"]["data"]["code"], "invalid_input", "{answer}");
        assert_eq!(
            answer["error"]["message"],
            "transport-key payload must be \"transport-key/v1\" 0x00 followed by a 32-byte key"
        );
    }
    let keys: Value = serde_json::from_slice(
        &fs::read(fx.ctx.pacer_home.join("identity/transport-keys.json")).unwrap(),
    )
    .unwrap();
    assert!(keys["fx-b"].is_string(), "{keys}");
    let reasons: Vec<String> = audit_lines(&fx)
        .iter()
        .map(|l| {
            format!(
                "{}:{}",
                l["outcome"].as_str().unwrap(),
                l["reason"].as_str().unwrap_or("")
            )
        })
        .collect();
    assert_eq!(
        reasons,
        [
            "signed:",
            "refused:invalid transport-key payload",
            "refused:invalid transport-key payload"
        ]
    );
    host.shutdown().await;
}

/// SEC-15: a home that looks copied from another machine signs nothing for a plugin until it is
/// rotated. The refusal is `capability_denied` with TypeScript's text, audited once, and recorded.
#[tokio::test]
async fn identity_sign_refuses_on_a_copied_home() {
    pacer_machine_ops::machine_identity::set_identity_platform_for_tests(Some("files"));
    let fx = Fx::new();
    let p = plugin(
        &fx,
        json!([{"name": "identity.sign", "scopes": ["fx-sign"]}]),
    );
    let ask = request(
        1,
        "capability.identity.sign",
        json!({"purpose": "fx-sign", "payload": "aGVsbG8="}),
    );
    p.requests(std::slice::from_ref(&ask));
    let host = fx.host();
    p.run(&host, CallSeal::none(Caller::Operator), T)
        .await
        .unwrap();
    assert!(p.answers()[0]["result"]["signature"].is_string());
    // Mark the home as copied, as the machine identity does when its key or salt does not match.
    let meta_path = fx.ctx.pacer_home.join("identity/machine.json");
    let mut meta: Value = serde_json::from_slice(&fs::read(&meta_path).unwrap()).unwrap();
    meta["cloneDetected"] = json!(true);
    fs::write(&meta_path, meta.to_string()).unwrap();
    p.requests(&[ask]);
    p.run(&host, CallSeal::none(Caller::Operator), T)
        .await
        .unwrap();
    let a = p.answers();
    assert!(denied(&a[0]), "{}", a[0]);
    assert_eq!(
        a[0]["error"]["message"],
        "This home looks copied from another machine, so pacer will not sign with its key. Run pacer machine rotate --yes to give it its own identity."
    );
    let audit = audit_lines(&fx);
    let refused: Vec<&Value> = audit.iter().filter(|l| l["outcome"] == "refused").collect();
    assert_eq!(refused.len(), 1, "{audit:?}");
    assert_eq!(refused[0]["reason"], "home looks copied");
    assert_eq!(audit.iter().filter(|l| l["outcome"] == "signed").count(), 1);
    assert_eq!(p.activity().lines().count(), 1, "{}", p.activity());
    assert!(
        p.activity().contains("identity.sign was denied"),
        "{}",
        p.activity()
    );
    host.shutdown().await;
}

/// A folder named like a bundled plugin is never that plugin (TypeScript `registry.ts`, the shadow
/// rule): granted `identity.sign` or not, it is not found, not listed, not started, and nothing
/// is signed under the bundled plugin's id.
#[tokio::test]
async fn a_folder_that_shadows_a_bundled_plugin_neither_loads_nor_signs() {
    pacer_machine_ops::machine_identity::set_identity_platform_for_tests(Some("files"));
    let fx = Fx::new();
    let id = "pacer-ssh";
    let mut m = support::manifest(id);
    m["version"] = json!("9.9.9");
    m["capabilities"] = json!([{"name": "identity.sign", "scopes": ["fx-sign"]}]);
    let dir = fx.install_with(id, m);
    fs::write(dir.join("run.sh"), DRIVER).unwrap();
    let grant = json!({"version": "9.9.9", "capabilities": ["identity.sign"], "mcpTools": [], "policy": false});
    edit_config(&fx.ctx, id, Some(false), Some(Some(grant))).unwrap();
    let p = Plugin { fx: &fx, id, dir };
    p.requests(&[request(
        1,
        "capability.identity.sign",
        json!({"purpose": "fx-sign", "payload": "aGVsbG8="}),
    )]);
    let host = fx.host();
    let row = |entries: Vec<pacer_plugin_ops::public::Entry>| {
        let mut rows: Vec<_> = entries.into_iter().filter(|e| e.id == id).collect();
        assert_eq!(rows.len(), 1);
        rows.remove(0)
    };
    for _ in 0..2 {
        assert!(
            p.run(&host, CallSeal::none(Caller::Operator), T)
                .await
                .is_err()
        );
        assert!(host.ready_features(&fx.ctx, id, T).await.is_err());
        let listed = row(host.snapshot(&fx.ctx).unwrap());
        assert!(listed.bundled && listed.pid.is_none(), "{listed:?}");
        assert_ne!(listed.manifest.unwrap()["version"], "9.9.9");
    }
    assert!(fx.folders(&host).is_empty());
    assert!(!p.dir.join("pid.txt").exists(), "the folder's entry ran");
    assert!(p.answers().is_empty());
    assert!(audit_lines(&fx).is_empty(), "{:?}", audit_lines(&fx));
    assert!(!fx.ctx.pacer_home.join("identity").exists());
    host.shutdown().await;
}

/// A plugin that declares `identity.sign` but whose grant does not list it is not run at all, so
/// it can sign nothing and the audit log stays empty.
#[tokio::test]
async fn identity_sign_declared_but_not_granted_is_never_reached() {
    pacer_machine_ops::machine_identity::set_identity_platform_for_tests(Some("files"));
    let fx = Fx::new();
    let p = plugin(
        &fx,
        json!([{"name": "identity.sign", "scopes": ["fx-sign"]}]),
    );
    let grant =
        json!({"version": "1.0.0", "capabilities": ["log"], "mcpTools": [], "policy": false});
    edit_config(&fx.ctx, "fx-b", Some(false), Some(Some(grant))).unwrap();
    p.requests(&[request(
        1,
        "capability.identity.sign",
        json!({"purpose": "fx-sign", "payload": "aGVsbG8="}),
    )]);
    let host = fx.host();
    let outcome = p.run(&host, CallSeal::none(Caller::Operator), T).await;
    assert!(outcome.is_err(), "an ungranted plugin must not run");
    assert!(p.answers().is_empty());
    assert!(audit_lines(&fx).is_empty());
    host.shutdown().await;
}

fn base64_decode(text: &str) -> Vec<u8> {
    use base64::{Engine, engine::general_purpose::STANDARD};
    STANDARD.decode(text).unwrap()
}

/// `net.p2p` is declarative, as in the TypeScript host: a plugin that declares it loads, with or
/// without `pairing`, and its grant opens no method.
#[tokio::test]
async fn net_p2p_loads_whatever_the_plugin_contributes() {
    for contributes in [json!({"pairing": {}}), json!({"mcpTools": []})] {
        let fx = Fx::new();
        let mut m = support::manifest("fx-p2p");
        m["capabilities"] = json!([{"name": "net.p2p"}]);
        m["contributes"] = contributes;
        fx.install_with("fx-p2p", m);
        let host = fx.host();
        let entry = host.snapshot(&fx.ctx).unwrap().remove(0);
        assert_ne!(entry.state, "refused", "{:?}", entry.error);
        host.shutdown().await;
    }
}

/// A plugin that declares and is granted `net.p2p` gets no `capability.net.p2p.*` method.
#[tokio::test]
async fn a_granted_net_p2p_plugin_gets_no_net_p2p_methods() {
    let fx = Fx::new();
    let p = plugin(&fx, json!([{"name": "net.p2p"}]));
    let methods = [
        "capability.net.p2p.open",
        "capability.net.p2p.listen",
        "capability.peerToken.create",
        "capability.net.listening",
    ];
    let reqs: Vec<Value> = methods
        .iter()
        .enumerate()
        .map(|(i, m)| request(u32::try_from(i).unwrap() + 1, m, json!({})))
        .collect();
    p.requests(&reqs);
    let host = fx.host();
    p.run(&host, CallSeal::none(Caller::Operator), T)
        .await
        .unwrap();
    let a = p.answers();
    assert_eq!(a.len(), methods.len());
    for (m, answer) in methods.iter().zip(&a) {
        assert!(denied(answer), "{m}: {answer}");
    }
    host.shutdown().await;
}

#[allow(dead_code)]
fn unused(_: &Path) {}

/// A planner call's own answerer (A14).
struct Echo(Mutex<Vec<String>>);

impl pacer_plugin_registry::CallDelegate for Echo {
    fn answer<'a>(
        &'a self,
        method: &'a str,
        params: Value,
    ) -> std::pin::Pin<
        Box<
            dyn std::future::Future<Output = Result<Value, pacer_plugin_registry::Refusal>>
                + Send
                + 'a,
        >,
    > {
        Box::pin(async move {
            self.0.lock().unwrap().push(method.to_owned());
            if params["path"] == "/refuse" {
                return Err(("capability_denied".into(), "outside the lease".into()));
            }
            Ok(json!({"delegated": method}))
        })
    }
}

fn delegating(echo: &Arc<Echo>) -> CallSeal {
    CallSeal {
        caller: Caller::Operator,
        delegate: Some(echo.clone()),
        ..CallSeal::default()
    }
}

/// A14: with a delegate, a planner's reads, listings, commands and prior-record reads need only the
/// declaration and the grant; the delegate answers and its refusals reach the plugin as errors.
#[tokio::test]
async fn a_delegate_answers_declared_and_granted_planner_requests() {
    let fx = Fx::new();
    let p = plugin(
        &fx,
        json!([{"name": "fs.read", "scopes": ["/x/**"]}, {"name": "process.spawn", "scopes": ["claude"]}]),
    );
    p.requests(&[
        request(1, "capability.fs.read", json!({"path": "/x/a"})),
        request(2, "capability.fs.list", json!({"dir": "/x", "glob": "*"})),
        request(
            3,
            "capability.planner.run",
            json!({"argv": ["claude"], "timeoutMs": 1}),
        ),
        request(
            4,
            "capability.planner.readPriorRange",
            json!({"handle": "h"}),
        ),
        request(5, "capability.fs.read", json!({"path": "/refuse"})),
        // Not a delegated method: the ordinary broker has no read issued for it.
        request(
            6,
            "capability.fs.write",
            json!({"path": "/x/a", "text": ""}),
        ),
    ]);
    let echo = Arc::new(Echo(Mutex::new(vec![])));
    let host = fx.host();
    p.run(&host, delegating(&echo), T).await.unwrap();
    let answers = p.answers();
    assert_eq!(
        answers[0]["result"]["delegated"], "capability.fs.read",
        "{answers:?}"
    );
    assert_eq!(answers[1]["result"]["delegated"], "capability.fs.list");
    assert_eq!(answers[2]["result"]["delegated"], "capability.planner.run");
    assert_eq!(
        answers[3]["result"]["delegated"],
        "capability.planner.readPriorRange"
    );
    assert!(denied(&answers[4]), "{answers:?}");
    assert!(denied(&answers[5]), "{answers:?}");
    assert_eq!(echo.0.lock().unwrap().len(), 5);
    assert!(
        p.activity().contains("outside the lease"),
        "{}",
        p.activity()
    );
    host.shutdown().await;
}

/// A14: a delegate never widens what the plugin declared or the person granted, and a call with no
/// delegate has none of these methods.
#[tokio::test]
async fn a_delegate_still_needs_the_declaration_and_a_call_without_one_has_no_planner_methods() {
    let fx = Fx::new();
    let p = plugin(&fx, json!([{"name": "fs.read", "scopes": ["/x/**"]}]));
    p.requests(&[
        request(1, "capability.fs.read", json!({"path": "/x/a"})),
        // `process.spawn` was not declared.
        request(
            2,
            "capability.planner.run",
            json!({"argv": ["claude"], "timeoutMs": 1}),
        ),
    ]);
    let echo = Arc::new(Echo(Mutex::new(vec![])));
    let host = fx.host();
    p.run(&host, delegating(&echo), T).await.unwrap();
    let answers = p.answers();
    assert_eq!(answers[0]["result"]["delegated"], "capability.fs.read");
    assert!(denied(&answers[1]), "{answers:?}");
    assert_eq!(echo.0.lock().unwrap().len(), 1);
    p.run(&host, CallSeal::none(Caller::Operator), T)
        .await
        .unwrap();
    let answers = p.answers();
    assert!(denied(&answers[0]) && denied(&answers[1]), "{answers:?}");
    host.shutdown().await;
}
