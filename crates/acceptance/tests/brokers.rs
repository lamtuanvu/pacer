//! S2.12 scenarios: the capability brokers of outside plugins inside `pacer serve`, with the
//! TypeScript core off, through the real `pacer _attempt-exec` gate. A `test-seams` build
//! reads each call's issued resources from `$PACER_HOME/test-seals/<id>.json` (the call
//! here is `plugin.doctor`'s `diagnostic.ping`). Fixture plugins are `/bin/sh` drivers in
//! the sandbox's own `PACER_HOME`; nothing here touches an installed plugin or the real home.
#![allow(clippy::unwrap_used)]
use pacer_acceptance::{Opts, Sandbox, Service};
use serde_json::{Value, json};
use std::{
    fs,
    io::{Read, Write},
    net::TcpListener,
    os::unix::fs::PermissionsExt,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};

const STRATEGY: &str =
    "planner: claude-code\naccounts:\n  claude: {kind: claude}\nrunners:\n  claude-code: {}\n";

/// On `diagnostic.ping` it sends each request in `reqs.txt` and records the answers.
const DRIVER: &str = r#"#!/bin/sh
reply() { printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$1" "$2"; }
while IFS= read -r line; do
  case "$line" in *'"method":"$/cancel"'*) echo cancel >> cancel.txt; continue;; esac
  id=$(printf '%s' "$line" | grep -o '"id":[0-9][0-9]*' | head -1 | cut -d: -f2)
  case "$line" in
    *'"method":"plugin.hello"'*)
      feat=$(cat features.txt 2>/dev/null || echo '[]')
      reply "$id" "{\"id\":\"$PACER_PLUGIN_ID\",\"version\":\"1.0.0\",\"protocol\":\"$PACER_PLUGIN_PROTOCOL\",\"contributes\":[],\"features\":$feat}";;
    *'"method":"diagnostic.ping"'*)
      : > ans.txt
      while IFS= read -r req <&3; do
        printf '%s\n' "$req" | sed "s/@CALL@/$id/g"
        IFS= read -r ans
        printf '%s\n' "$ans" >> ans.txt
      done 3< reqs.txt
      reply "$id" "$(cat final.txt 2>/dev/null || echo '{}')";;
    *) reply "$id" '{}';;
  esac
done
"#;

fn sandbox() -> Sandbox {
    let mut opts = Opts::core_off();
    opts.strategy_yaml = Some(STRATEGY.to_owned());
    Sandbox::new(opts)
}

fn serve(sb: &mut Sandbox) -> Service {
    let service = sb.serve();
    assert!(
        sb.wait_until(Duration::from_secs(90), || !sb.core_skips().is_empty()),
        "the status timer's first refresh did not run"
    );
    sb.allow_core_reach("plugin core link");
    service
}

struct Fixture {
    id: &'static str,
    dir: PathBuf,
    home: String,
}

fn install(sb: &Sandbox, caps: Value) -> Fixture {
    let id = "fx-broker";
    let root = sb.pacer_home().join("plugins");
    let dir = root.join(id);
    fs::create_dir_all(&dir).unwrap();
    for path in [&root, &dir] {
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let mut capabilities = vec![json!({"name": "log"})];
    capabilities.extend(caps.as_array().unwrap().iter().cloned());
    let manifest = json!({
        "id": id, "version": "1.0.0", "publisher": "fixture", "host": ">=1.13.0",
        "tier": "free", "reentrant": false, "entry": "run.sh",
        "capabilities": capabilities, "contributes": {"mcpTools": []}
    });
    fs::write(dir.join("pacer-plugin.json"), manifest.to_string()).unwrap();
    fs::set_permissions(
        dir.join("pacer-plugin.json"),
        fs::Permissions::from_mode(0o644),
    )
    .unwrap();
    fs::write(dir.join("run.sh"), DRIVER).unwrap();
    fs::set_permissions(dir.join("run.sh"), fs::Permissions::from_mode(0o755)).unwrap();
    Fixture {
        id,
        dir,
        home: sb.pacer_home().display().to_string(),
    }
}

impl Fixture {
    fn requests(&self, reqs: &[Value]) {
        let text: String = reqs
            .iter()
            .map(|r| format!("{}\n", r.to_string().replace("\"@CALL@\"", "@CALL@")))
            .collect();
        fs::write(self.dir.join("reqs.txt"), text).unwrap();
    }

    fn seal(&self, sb: &Sandbox, seal: &Value) {
        let dir = sb.pacer_home().join("test-seals");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join(format!("{}.json", self.id)), seal.to_string()).unwrap();
    }

    fn answers(&self) -> Vec<Value> {
        fs::read_to_string(self.dir.join("ans.txt"))
            .unwrap_or_default()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }
}

fn ok(sb: &Sandbox, service: &Service, op: &str, params: Value) -> Value {
    let reply = sb.http(service, op, params);
    assert_eq!(reply.status, 200, "{op}: {}", reply.body);
    reply.json()["result"].clone()
}

fn enable_and_ping(sb: &Sandbox, service: &Service, id: &str) -> Value {
    ok(
        sb,
        service,
        "plugin.enable",
        json!({"id": id, "grant": true}),
    );
    ok(sb, service, "plugin.doctor", json!({"id": id}))["reports"][0].clone()
}

fn request(n: u32, method: &str, params: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": 900 + n, "method": method, "params": params})
}

fn denied(answer: &Value) -> bool {
    answer["error"]["data"]["code"] == "capability_denied"
}

trait ContainsText {
    fn exists_and_contains(&self, text: &str) -> bool;
}

impl ContainsText for PathBuf {
    fn exists_and_contains(&self, text: &str) -> bool {
        fs::read_to_string(self).is_ok_and(|s| s.contains(text))
    }
}

fn alive(pid: i64) -> bool {
    std::process::Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// 1 and 6: a read stays inside the issued files and the declared scope; `..` and a link out
/// of the scope are denied.
#[test]
fn b1_reads_cannot_leave_the_scope_by_dots_or_links() {
    let mut sb = sandbox();
    let fx = install(
        &sb,
        json!([{"name": "fs.read", "scopes": ["${PACER_HOME}/cache/*.json"]}]),
    );
    let home = fx.home.clone();
    let cache = sb.pacer_home().join("cache");
    let secrets = sb.pacer_home().join("secrets");
    fs::create_dir_all(&cache).unwrap();
    fs::create_dir_all(&secrets).unwrap();
    fs::write(cache.join("a.json"), "{\"a\":1}").unwrap();
    fs::write(secrets.join("k.key"), "TOPSECRET").unwrap();
    std::os::unix::fs::symlink(secrets.join("k.key"), cache.join("link.json")).unwrap();
    let read = |p: String| json!({"path": p});
    fx.requests(&[
        request(
            1,
            "capability.fs.read",
            read(format!("{home}/cache/a.json")),
        ),
        request(
            2,
            "capability.fs.read",
            read(format!("{home}/cache/../secrets/k.key")),
        ),
        request(
            3,
            "capability.fs.read",
            read(format!("{home}/cache/link.json")),
        ),
        request(
            4,
            "capability.fs.read",
            read(format!("{home}/secrets/k.key")),
        ),
    ]);
    fx.seal(
        &sb,
        &json!({"caller": "task", "resources": {"reads": [
            {"path": format!("{home}/cache/a.json"), "kind": "file"},
            {"path": format!("{home}/cache/link.json"), "kind": "file"},
            {"path": format!("{home}/secrets/k.key"), "kind": "file"},
        ]}}),
    );
    let service = serve(&mut sb);
    let report = enable_and_ping(&sb, &service, fx.id);
    assert_eq!(report["ok"], true, "{report}");
    let a = fx.answers();
    assert!(
        a[0]["error"].is_null() && a[0].to_string().contains("a"),
        "{}",
        a[0]
    );
    for (n, answer) in a.iter().enumerate().skip(1).take(3) {
        assert!(answer.get("error").is_some(), "request {n}: {answer}");
        assert!(!answer.to_string().contains("TOPSECRET"), "{answer}");
    }
    // `..`, a link out of the scope and an out-of-scope file: all denied and recorded.
    assert!(denied(&a[1]) && denied(&a[2]) && denied(&a[3]), "{a:?}");
    let activity =
        fs::read_to_string(sb.pacer_home().join("state/activity.jsonl")).unwrap_or_default();
    assert!(
        activity.matches("fs.read was denied").count() >= 3,
        "denials are recorded: {activity}"
    );
}

/// 2: a command scoped to a program runs only as issued; `sh -c` is denied; the child has
/// no `PACER_*` variable.
#[test]
fn b2_a_scoped_command_runs_only_as_issued_with_no_pacer_variables() {
    let mut sb = sandbox();
    let fx = install(&sb, json!([{"name": "process.spawn", "scopes": ["env"]}]));
    let spawn = |argv: Value| json!({"argv": argv, "timeoutMs": 5000});
    fx.requests(&[
        request(1, "capability.process.spawn", spawn(json!(["env"]))),
        request(
            2,
            "capability.process.spawn",
            spawn(json!(["sh", "-c", "env"])),
        ),
    ]);
    fx.seal(
        &sb,
        &json!({"resources": {"commands": [{"argv": ["/usr/bin/env"], "timeoutMs": 5000}]}}),
    );
    let service = serve(&mut sb);
    assert_eq!(enable_and_ping(&sb, &service, fx.id)["ok"], true);
    let a = fx.answers();
    let out = a[0]["result"]["stdout"].as_str().unwrap_or_default();
    assert!(out.contains("PATH=") && !out.contains("PACER_"), "{}", a[0]);
    assert!(denied(&a[1]), "{}", a[1]);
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

fn reply(status: &str, extra: &str, body: &str) -> String {
    format!(
        "HTTP/1.1 {status}\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

/// 3: HTTP to one host; a redirect that leaves it is refused; the bearer never returns.
#[test]
fn b3_http_refuses_a_redirect_and_never_returns_the_bearer() {
    let mut sb = sandbox();
    let (port, seen) = serve_http(vec![
        reply("200 OK", "", "authed"),
        reply("302 Found", "Location: http://example.com/\r\n", ""),
    ]);
    let fx = install(
        &sb,
        json!([{"name": "net.http", "scopes": ["127.0.0.1"]}, {"name": "secrets.resolve"}]),
    );
    let origin = format!("http://127.0.0.1:{port}");
    let get = |path: &str, auth: bool| {
        let mut r = json!({"url": format!("{origin}{path}"), "method": "GET", "timeoutMs": 5000});
        if auth {
            r["authorization"] = json!({"secretRef": "env:API_TOKEN"});
        }
        json!(r)
    };
    fx.requests(&[
        request(1, "capability.net.http", get("/auth", true)),
        request(2, "capability.net.http", get("/moved", false)),
        request(
            3,
            "capability.net.http",
            json!({"url": "http://localhost:9/", "method": "GET", "timeoutMs": 5000}),
        ),
    ]);
    fx.seal(
        &sb,
        &json!({
            "resources": {"http": {"hosts": ["127.0.0.1"], "origins": [origin]}},
            "credentials": {"env:API_TOKEN": "S3CR3T-TOKEN"}
        }),
    );
    let service = serve(&mut sb);
    assert_eq!(enable_and_ping(&sb, &service, fx.id)["ok"], true);
    let a = fx.answers();
    assert_eq!(a[0]["result"]["body"], "authed", "{}", a[0]);
    assert!(a[1].to_string().contains("redirect"), "{}", a[1]);
    assert!(denied(&a[2]), "{}", a[2]);
    for answer in &a {
        assert!(!answer.to_string().contains("S3CR3T-TOKEN"), "{answer}");
    }
    assert!(
        seen.lock()
            .unwrap()
            .join("\n")
            .contains("Bearer S3CR3T-TOKEN")
    );
}

/// 4: a call that passes its deadline kills the spawned process tree before it returns.
#[test]
fn b4_a_call_past_its_deadline_kills_the_spawned_tree() {
    let mut sb = sandbox();
    let fx = install(&sb, json!([{"name": "process.spawn", "scopes": ["sh"]}]));
    let pidfile = sb.pacer_home().join("sleep.pid");
    let script = format!("sleep 120 & echo $! > {}; wait", pidfile.display());
    fx.requests(&[request(
        1,
        "capability.process.spawn",
        json!({"argv": ["sh", "-c", script], "timeoutMs": 120000}),
    )]);
    fx.seal(
        &sb,
        &json!({"resources": {"commands": [{"argv": ["/bin/sh", "-c", script], "timeoutMs": 120000}]}}),
    );
    let service = serve(&mut sb);
    let report = enable_and_ping(&sb, &service, fx.id);
    assert_eq!(report["ok"], false, "{report}");
    assert!(
        report["error"]
            .as_str()
            .unwrap()
            .starts_with("plugin_timeout"),
        "{report}"
    );
    let pid: i64 = fs::read_to_string(&pidfile)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert!(
        sb.wait_until(Duration::from_secs(10), || !alive(pid)),
        "the spawned tree outlived the call"
    );
    assert!(
        // The driver is waiting for an answer when `$/cancel` arrives, so it records it as one.
        sb.wait_until(Duration::from_secs(10), || fx
            .dir
            .join("ans.txt")
            .exists_and_contains("$/cancel")),
        "no $/cancel reached the plugin"
    );
}

/// 5: a plugin without the grant is denied and the refusal is in the activity log; so is a
/// capability outside plugins do not have, even when declared.
#[test]
fn b5_a_denied_capability_leaves_an_activity_record() {
    let mut sb = sandbox();
    let fx = install(&sb, json!([]));
    fx.requests(&[
        request(
            1,
            "capability.fs.read",
            json!({"path": format!("{}/strategy.yaml", fx.home)}),
        ),
        request(2, "capability.hosts.open", json!({"alias": "a"})),
        request(3, "capability.secrets.resolve", json!({"ref": "env:X"})),
    ]);
    let service = serve(&mut sb);
    assert_eq!(enable_and_ping(&sb, &service, fx.id)["ok"], true);
    let a = fx.answers();
    assert!(a.iter().all(denied), "{a:?}");
    let log = fs::read_to_string(sb.pacer_home().join("state/activity.jsonl")).unwrap();
    let lines: Vec<&str> = log.lines().filter(|l| l.contains("fx-broker")).collect();
    assert!(lines.len() >= 3, "{log}");
    assert!(
        lines[0].contains("\"kind\":\"plugin_state\"") && lines[0].contains("fs.read"),
        "{log}"
    );
}

/// Chunked results are for `usage.read` only (TS parity): the doctor's ping cannot send a
/// result in pieces, even from a plugin that negotiated the feature. The assembly itself, for
/// `usage.read`, is covered by the registry's library tests until S2.14 adds a caller.
#[test]
fn b6_a_chunked_result_is_refused_outside_usage_read() {
    use base64::{Engine, engine::general_purpose::STANDARD};
    let mut sb = sandbox();
    let fx = install(&sb, json!([]));
    fs::write(fx.dir.join("features.txt"), "[\"chunkedResults\"]").unwrap();
    let body = br#"{"rows":[1,2,3]}"#;
    fx.requests(&[request(
        1,
        "$/resultChunk",
        json!({"request": "@CALL@", "offset": 0, "base64": STANDARD.encode(body)}),
    )]);
    fs::write(
        fx.dir.join("final.txt"),
        json!({"_chunkedResult": {"bytes": body.len()}}).to_string(),
    )
    .unwrap();
    let service = serve(&mut sb);
    let report = enable_and_ping(&sb, &service, fx.id);
    assert_eq!(report["ok"], false, "{report}");
    let log = fs::read_to_string(sb.pacer_home().join("state/activity.jsonl")).unwrap_or_default();
    assert!(log.contains("resultChunk"), "{log}");
}
