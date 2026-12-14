//! S2.14 scenarios: plugin tools, commands and the scoped capabilities `fs.tree` and
//! `usage.state` inside `pacer serve`, with the TypeScript core off, through the real
//! `pacer _attempt-exec` gate. Fixture plugins are `/bin/sh` drivers in the sandbox's own
//! `PACER_HOME`; nothing here touches an installed plugin or the real home. A person is
//! the caller that holds a hashed browser session (written into the sandbox's own
//! `app/sessions.json`); a task is the caller that holds a work grant (a row in the
//! sandbox's own `tasks.db`).
#![allow(clippy::unwrap_used)]
use pacer_acceptance::{Opts, Sandbox, Service};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{Read, Write},
    net::TcpStream,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    time::Duration,
};

const STRATEGY: &str =
    "planner: claude-code\naccounts:\n  claude: {kind: claude}\nrunners:\n  claude-code: {}\n";

/// A tool or command call is answered from `reply.txt` (or `cmd.txt`); `mode` `die` exits in the
/// call. Requests in `reqs.txt` are sent first, and their answers are written to `ans.txt`.
const DRIVER: &str = r#"#!/bin/sh
reply() { printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$1" "$2"; }
brokered() {
  : > ans.txt
  while IFS= read -r req <&3; do
    printf '%s\n' "$req" | sed "s/@CALL@/$1/g"
    IFS= read -r ans
    printf '%s\n' "$ans" >> ans.txt
  done 3< reqs.txt
}
while IFS= read -r line; do
  case "$line" in *'"method":"$/cancel"'*) continue;; esac
  id=$(printf '%s' "$line" | grep -o '"id":[0-9][0-9]*' | head -1 | cut -d: -f2)
  case "$line" in
    *'"method":"plugin.hello"'*)
      reply "$id" "{\"id\":\"$PACER_PLUGIN_ID\",\"version\":\"1.0.0\",\"protocol\":\"$PACER_PLUGIN_PROTOCOL\",\"contributes\":[],\"features\":[]}";;
    *'"method":"mcpTool.call"'*)
      printf '%s\n' "$line" > last.txt
      [ "$(cat mode 2>/dev/null)" = die ] && exit 3
      brokered "$id"
      reply "$id" '{"content":[{"type":"text","text":"echoed"}],"isError":false}';;
    *'"method":"command.run"'*)
      printf '%s\n' "$line" > last.txt
      [ "$(cat mode 2>/dev/null)" = die ] && exit 3
      brokered "$id"
      reply "$id" '{"stdout":"counted\n","stderr":"","exitCode":0}';;
    *'"method":"ui.action"'*)
      : > action-started
      [ -f slow ] && sleep 4
      reply "$id" '{"result":"done"}';;
    *'"method":"diagnostic.ping"'*)
      brokered "$id"
      reply "$id" '{}';;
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
    sb.serve_ready()
}

struct Fixture {
    dir: PathBuf,
}

const ID: &str = "fx-tools";

fn install(sb: &Sandbox) -> Fixture {
    let root = sb.pacer_home().join("plugins");
    let dir = root.join(ID);
    fs::create_dir_all(&dir).unwrap();
    for path in [&root, &dir] {
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let manifest = json!({
        "id": ID, "version": "1.0.0", "publisher": "fixture", "host": ">=1.13.0",
        "tier": "free", "reentrant": false, "entry": "run.sh",
        "capabilities": [{"name": "log"}, {"name": "fs.tree"}, {"name": "usage.state"}, {"name": "config.get"},
            {"name": "fs.read", "scopes": ["${PACER_HOME}/cache/*.json"]}],
        "contributes": {
            "mcpTools": [{"name": "echo", "description": "Echo.", "inputSchema": {"type": "object"}}],
            "commands": [{"name": "count", "summary": "Count."}],
            "ui": {"activity": [{"id": "main", "title": "Main", "icon": "list", "view": "main"}], "settings": [{"id": "cfg", "title": "Settings", "schema": {"fields": {"required": {"type": "boolean", "title": "Required"}}}}]}
        }
    });
    fs::write(dir.join("pacer-plugin.json"), manifest.to_string()).unwrap();
    fs::set_permissions(
        dir.join("pacer-plugin.json"),
        fs::Permissions::from_mode(0o644),
    )
    .unwrap();
    fs::write(dir.join("run.sh"), DRIVER).unwrap();
    fs::set_permissions(dir.join("run.sh"), fs::Permissions::from_mode(0o755)).unwrap();
    Fixture { dir }
}

impl Fixture {
    fn requests(&self, reqs: &[Value]) {
        let text: String = reqs
            .iter()
            .map(|r| format!("{}\n", r.to_string().replace("\"@CALL@\"", "@CALL@")))
            .collect();
        fs::write(self.dir.join("reqs.txt"), text).unwrap();
    }

    fn answers(&self) -> Vec<Value> {
        fs::read_to_string(self.dir.join("ans.txt"))
            .unwrap_or_default()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }

    fn last_call(&self) -> Value {
        serde_json::from_str(&fs::read_to_string(self.dir.join("last.txt")).unwrap()).unwrap()
    }
}

fn request(n: u32, method: &str, params: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": 900 + n, "method": method, "params": params})
}

/// The service's own bearer token is a local program that is not the person: a planner.
fn ok(sb: &Sandbox, service: &Service, op: &str, params: Value) -> Value {
    let reply = sb.http(service, op, params);
    assert_eq!(reply.status, 200, "{op}: {}", reply.body);
    reply.json()["result"].clone()
}

/// A plain HTTP request with its own credentials, as a task or a person makes it.
fn call_as(
    service: &Service,
    op: &str,
    bearer: &str,
    extra: &[(&str, &str)],
    params: Value,
) -> (u16, Value) {
    let body = params.to_string();
    let authorization = if bearer.is_empty() {
        String::new()
    } else {
        format!("Authorization: Bearer {bearer}\r\n")
    };
    let mut head = format!(
        "POST /v3/ops/{op} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\n{authorization}Connection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n",
        service.port,
        body.len()
    );
    for (name, value) in extra {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    head.push_str("\r\n");
    let mut stream = TcpStream::connect(("127.0.0.1", service.port)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(60)))
        .unwrap();
    // A refusal may close the connection before the body is sent; that is a refusal (status 0
    // when not even a status line arrived).
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(body.as_bytes());
    let mut raw = Vec::new();
    let _ = stream.read_to_end(&mut raw);
    let text = String::from_utf8_lossy(&raw).into_owned();
    let status = text
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let body = text.split_once("\r\n\r\n").map_or("", |(_, b)| b);
    // A chunked body keeps its sizes between the lines; the JSON is on one of them.
    let json = body
        .lines()
        .find_map(|l| serde_json::from_str::<Value>(l).ok())
        .unwrap_or(Value::Null);
    (status, json)
}

/// A browser session the service accepts: its hash is what the service stores.
fn person(sb: &Sandbox) -> String {
    let value = "ab".repeat(32);
    let dir = sb.pacer_home().join("app");
    fs::create_dir_all(&dir).unwrap();
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
    let hash = hex::encode(Sha256::digest(value.as_bytes()));
    fs::write(
        dir.join("sessions.json"),
        json!([{"hash": hash, "expiresAt": 4_000_000_000.0}]).to_string(),
    )
    .unwrap();
    fs::set_permissions(dir.join("sessions.json"), fs::Permissions::from_mode(0o600)).unwrap();
    value
}

/// A running task with a work grant; returns its bearer and its folder.
fn task(sb: &Sandbox) -> (String, PathBuf) {
    let worktree = sb.pacer_home().join("worktrees/repo/t-1");
    fs::create_dir_all(worktree.join("src")).unwrap();
    fs::write(worktree.join("src/a.txt"), "hello").unwrap();
    let token = task_recorded_at(sb, &worktree);
    (token, worktree)
}

/// The same task, with the folder recorded as `recorded` (which may be a link).
fn task_recorded_at(sb: &Sandbox, recorded: &Path) -> String {
    let token = format!("pwg_{}", "c".repeat(64));
    let worktree = recorded.to_path_buf();
    let record = json!({"state": "running", "attempts": [], "worktree": worktree.display().to_string(), "brief": {}});
    // The task table is the store's own; the grant table is the core's, which this scenario
    // adds because the sandbox runs with the core off.
    let mut store = pacer_store::TaskStore::open(sb.pacer_home()).unwrap();
    let conn = store.connection().unwrap();
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS work_grants(hash TEXT PRIMARY KEY, task_id TEXT NOT NULL, attempt INTEGER, expires REAL, revoked INTEGER DEFAULT 0, kind TEXT, conversation_id TEXT);",
    )
    .unwrap();
    conn.execute(
        "INSERT OR REPLACE INTO work_grants(hash,task_id,attempt,expires,revoked,kind) VALUES(?1,'t-1',1,4000000000.0,0,NULL)",
        [hex::encode(Sha256::digest(token.as_bytes()))],
    )
    .unwrap();
    conn.execute(
        "INSERT OR REPLACE INTO tasks(id, rev, state, created_at, updated_at, record) VALUES('t-1', 1, 'running', 1.0, 1.0, ?1)",
        [record.to_string()],
    )
    .unwrap();
    drop(store);
    token
}

fn code(reply: &Value) -> &str {
    reply["error"]["code"].as_str().unwrap_or("")
}

/// 1: a planner calls nothing until the person opts the plugin in; the opt-in is the person's alone.
#[test]
fn t1_a_planner_needs_the_persons_opt_in() {
    let mut sb = sandbox();
    install(&sb);
    let session = person(&sb);
    let service = serve(&mut sb);
    ok(
        &sb,
        &service,
        "plugin.enable",
        json!({"id": ID, "grant": true}),
    );

    let listed = ok(&sb, &service, "plugin.tool.list", json!({}));
    assert_eq!(listed["caller"], "planner", "{listed}");
    assert_eq!(listed["tools"], json!([]));

    let call = json!({"plugin": ID, "tool": "echo", "input": {}});
    let denied = sb.http(&service, "plugin.tool.call", call.clone());
    assert_eq!(code(&denied.json()), "not_allowed", "{}", denied.body);
    let denied = sb.http(
        &service,
        "plugin.command.run",
        json!({"plugin": ID, "command": "count", "argv": []}),
    );
    assert_eq!(code(&denied.json()), "not_allowed", "{}", denied.body);

    // The planner cannot opt itself in, over the service's own credentials.
    let own = sb.http(
        &service,
        "plugin.tool.allow",
        json!({"plugin": ID, "allow": true}),
    );
    assert_eq!(code(&own.json()), "not_allowed", "{}", own.body);
    let (status, reply) = call_as(
        &service,
        "plugin.tool.allow",
        &service.token,
        &[("X-Pacer-Session", &session)],
        json!({"plugin": ID, "allow": true}),
    );
    assert_eq!(status, 200, "{reply}");
    assert_eq!(reply["result"], json!({"plugin": ID, "allowed": true}));

    let listed = ok(&sb, &service, "plugin.tool.list", json!({}));
    assert_eq!(
        listed["tools"][0]["name"],
        format!("plugin__{ID}__echo"),
        "{listed}"
    );
    let done = ok(&sb, &service, "plugin.tool.call", call);
    assert_eq!(done["isError"], false, "{done}");
    assert_eq!(done["content"][0]["text"], "echoed");
    let cmd = ok(
        &sb,
        &service,
        "plugin.command.run",
        json!({"plugin": ID, "command": "count", "argv": ["a"]}),
    );
    assert_eq!(cmd["exitCode"], 0, "{cmd}");
    assert_eq!(cmd["stdout"], "counted\n");

    let unknown = sb.http(
        &service,
        "plugin.tool.call",
        json!({"plugin": ID, "tool": "nope", "input": {}}),
    );
    assert_eq!(code(&unknown.json()), "not_found", "{}", unknown.body);
    assert!(
        unknown.body.contains("echo"),
        "the hint names the tools: {}",
        unknown.body
    );

    // The person takes it back.
    let (status, _) = call_as(
        &service,
        "plugin.tool.allow",
        &service.token,
        &[("X-Pacer-Session", &session)],
        json!({"plugin": ID, "allow": false}),
    );
    assert_eq!(status, 200);
    let denied = sb.http(
        &service,
        "plugin.tool.call",
        json!({"plugin": ID, "tool": "echo", "input": {}}),
    );
    assert_eq!(code(&denied.json()), "not_allowed");
    // The person's own calls never need the opt-in.
    let (status, reply) = call_as(
        &service,
        "plugin.tool.list",
        &service.token,
        &[("X-Pacer-Session", &session)],
        json!({}),
    );
    assert_eq!(status, 200, "{reply}");
    assert_eq!(reply["result"]["caller"], "user");
}

/// 2: an executor with a work grant lists tools as an executor and the plugin is told its task
/// folder; with `fs.tree` it reads and writes that folder and nothing else.
#[test]
fn t2_an_executor_is_a_task_with_its_folder() {
    let mut sb = sandbox();
    let fx = install(&sb);
    let hidden = sb.pacer_home().join("plugins/fx-command-only");
    fs::create_dir_all(&hidden).unwrap();
    fs::write(
        hidden.join("pacer-plugin.json"),
        json!({
            "id":"fx-command-only", "version":"1.0.0", "publisher":"fixture", "host":">=1.13.0",
            "tier":"free", "entry":"run.sh", "capabilities":[],
            "contributes":{"commands":[{"name":"hidden","summary":"Disabled."}]}
        })
        .to_string(),
    )
    .unwrap();
    fs::write(hidden.join("run.sh"), "#!/bin/sh\nexit 97\n").unwrap();
    let (token, worktree) = task(&sb);
    let service = serve(&mut sb);
    ok(
        &sb,
        &service,
        "plugin.enable",
        json!({"id": ID, "grant": true}),
    );

    let (status, reply) = call_as(&service, "plugin.tool.list", &token, &[], json!({}));
    assert_eq!(status, 200, "{reply}");
    assert_eq!(reply["result"]["caller"], "executor", "{reply}");
    assert!(
        reply["result"].get("plugins").is_none(),
        "executor inventory leaked: {reply}"
    );
    assert_eq!(reply["result"]["tools"][0]["plugin"], ID);

    // The handle of the n-th granted folder is `tree-<n>`. Inside the folder: roots, list, read,
    // write. Outside it, through a link, and the repository's own metadata: refused.
    fs::write(sb.pacer_home().join("secret.txt"), "TOPSECRET").unwrap();
    std::os::unix::fs::symlink(
        sb.pacer_home().join("secret.txt"),
        worktree.join("link.txt"),
    )
    .unwrap();
    let tree = "tree-0";
    fx.requests(&[
        request(1, "capability.fs.tree.roots", json!({})),
        request(
            2,
            "capability.fs.tree.list",
            json!({"tree": tree, "path": "src"}),
        ),
        request(
            3,
            "capability.fs.tree.read",
            json!({"tree": tree, "path": "src/a.txt"}),
        ),
        request(
            4,
            "capability.fs.tree.write",
            json!({"tree": tree, "path": "src/b.txt", "base64": "aGk="}),
        ),
        request(
            5,
            "capability.fs.tree.read",
            json!({"tree": tree, "path": "../secret.txt"}),
        ),
        request(
            6,
            "capability.fs.tree.read",
            json!({"tree": tree, "path": "link.txt"}),
        ),
        request(
            7,
            "capability.fs.tree.read",
            json!({"tree": tree, "path": ".git/config"}),
        ),
        request(
            8,
            "capability.fs.tree.read",
            json!({"tree": "tree-1", "path": "src/a.txt"}),
        ),
    ]);
    let (status, reply) = call_as(
        &service,
        "plugin.tool.call",
        &token,
        &[],
        json!({"plugin": ID, "tool": "echo", "input": {}}),
    );
    assert_eq!(status, 200, "{reply}");
    assert_eq!(reply["result"]["isError"], false, "{reply}");
    let wire = fx.last_call()["params"]["caller"].clone();
    assert_eq!(wire["kind"], "executor", "{wire}");
    assert_eq!(wire["taskId"], "t-1");
    assert_eq!(wire["workdir"], worktree.display().to_string());
    let answers = fx.answers();
    let roots = &answers[0]["result"]["trees"];
    assert_eq!(roots.as_array().map(Vec::len), Some(1), "{roots}");
    assert_eq!(roots[0]["name"], "worktree");
    assert_eq!(roots[0]["mode"], "read-write");
    assert_eq!(
        roots[0]["path"],
        fs::canonicalize(&worktree).unwrap().display().to_string()
    );
    assert!(answers[1]["result"].is_object(), "{answers:?}");
    assert!(answers[2]["result"].is_object(), "{answers:?}");
    assert!(answers[3]["result"].is_object(), "{answers:?}");
    assert_eq!(
        fs::read_to_string(worktree.join("src/b.txt")).unwrap(),
        "hi"
    );
    for n in 4..8 {
        assert!(answers[n]["error"].is_object(), "{n}: {answers:?}");
    }

    // The person's own call brings no folder at all.
    let session = person(&sb);
    fx.requests(&[request(1, "capability.fs.tree.roots", json!({}))]);
    let (status, _) = call_as(
        &service,
        "plugin.tool.call",
        &service.token,
        &[("X-Pacer-Session", &session)],
        json!({"plugin": ID, "tool": "echo", "input": {}}),
    );
    assert_eq!(status, 200);
    assert_eq!(
        fx.answers()[0]["error"]["data"]["code"],
        "capability_denied"
    );
}

/// 3: a run grant, an assistant grant and an enforcement token cannot call a tool.
#[test]
fn t3_other_grants_cannot_call_tools() {
    let mut sb = sandbox();
    install(&sb);
    let service = serve(&mut sb);
    ok(
        &sb,
        &service,
        "plugin.enable",
        json!({"id": ID, "grant": true}),
    );
    // S6.W9 authenticates run grants before dispatch. Exercise both the dead
    // credential boundary (401) and a live run's wrong-operation boundary (403).
    let source = "id: plugin-tool-grant\nversion: 1\nentry: q\nsteps:\n  q:\n    type: human\n    decision: must\n    question:\n      text: Continue?\n      kind: yes_no\n  done:\n    type: end\nedges:\n  - [q, done]\n";
    ok(&sb, &service, "workflow.add", json!({"source":source}));
    let run = ok(
        &sb,
        &service,
        "run.start",
        json!({"workflow":"plugin-tool-grant","repo":sb.repo(),"brief":"Wait without launching an executor"}),
    );
    let run = run["id"].as_str().unwrap();
    let db = rusqlite::Connection::open(sb.pacer_home().join("state/tasks.db")).unwrap();
    db.execute("INSERT INTO workflow_turns(id,run_id,planner,status,started_at,deadline) VALUES ('plugin-tool-turn',?,'claude-code','running',1,9.0e15)", [run]).unwrap();
    let live = pacer_workflow_run::grant::issue(&db, run, "plugin-tool-turn", 9.0e15, 1.0).unwrap();
    drop(db);
    for (prefix, bearer, expected, live_run) in [
        (
            "prg_ unknown",
            format!("prg_{}", "d".repeat(64)),
            401,
            false,
        ),
        ("prg_ live", live, 403, true),
        ("pag_", format!("pag_{}", "d".repeat(64)), 403, false),
        ("pet_", format!("pet_{}", "d".repeat(64)), 403, false),
    ] {
        for (op, params) in [
            ("plugin.tool.list", json!({})),
            (
                "plugin.tool.call",
                json!({"plugin": ID, "tool": "echo", "input": {}}),
            ),
            (
                "plugin.command.run",
                json!({"plugin": ID, "command": "count", "argv": []}),
            ),
        ] {
            let (status, reply) = call_as(&service, op, &bearer, &[], params);
            assert_eq!(status, expected, "{prefix} {op}: {reply}");
            assert!(reply["result"].is_null(), "{prefix} {op}: {reply}");
            if live_run {
                // A verified run reaches the registry, which still refuses plugin authority.
                assert_eq!(code(&reply), "not_allowed", "{op}: {reply}");
            } else {
                // The front door never forwards these to a plugin operation.
                assert!(reply.is_null(), "{prefix} {op}: {reply}");
            }
        }
    }
    // A work grant that is not live is refused the same way and never becomes a planner.
    let (status, reply) = call_as(
        &service,
        "plugin.tool.list",
        &format!("pwg_{}", "e".repeat(64)),
        &[],
        json!({}),
    );
    assert_eq!(status, 403, "{reply}");
    assert_eq!(code(&reply), "not_allowed", "{reply}");
    assert!(reply["result"]["tools"].is_null(), "{reply}");
}

/// 5: a plugin killed during a call is `plugin_unavailable`, naming the plugin.
#[test]
fn t5_a_plugin_killed_in_a_call_is_unavailable() {
    let mut sb = sandbox();
    let fx = install(&sb);
    let session = person(&sb);
    let service = serve(&mut sb);
    ok(
        &sb,
        &service,
        "plugin.enable",
        json!({"id": ID, "grant": true}),
    );
    fs::write(fx.dir.join("mode"), "die").unwrap();

    let (status, reply) = call_as(
        &service,
        "plugin.tool.call",
        &service.token,
        &[("X-Pacer-Session", &session)],
        json!({"plugin": ID, "tool": "echo", "input": {}}),
    );
    assert_eq!(status, 200, "{reply}");
    assert_eq!(reply["result"]["isError"], true, "{reply}");
    let text = reply["result"]["content"][0]["text"].as_str().unwrap();
    assert!(
        text.contains(ID) && text.contains("plugin_unavailable"),
        "{text}"
    );

    let (status, reply) = call_as(
        &service,
        "plugin.command.run",
        &service.token,
        &[("X-Pacer-Session", &session)],
        json!({"plugin": ID, "command": "count", "argv": []}),
    );
    assert_ne!(status, 200, "{reply}");
    assert_eq!(code(&reply), "plugin_unavailable", "{reply}");
    assert!(
        reply["error"]["message"].as_str().unwrap().contains(ID),
        "{reply}"
    );
}

/// A stale revision is a conflict (the wire has no epoch on `ui.action`; the revisions of
/// visibility and settings are what the person's app sends back).
#[test]
fn t4_a_stale_revision_is_a_conflict() {
    let mut sb = sandbox();
    install(&sb);
    let service = serve(&mut sb);
    ok(
        &sb,
        &service,
        "plugin.enable",
        json!({"id": ID, "grant": true}),
    );
    let stale = sb.http(
        &service,
        "plugin.settings.set",
        json!({"plugin": ID, "values": {}, "expect_rev": 99}),
    );
    assert_eq!(code(&stale.json()), "conflict", "{}", stale.body);
}

/// `usage.state`: a store issued to the call is leased once; a store that was not issued is
/// refused; a store outside the home is never issued.
#[test]
fn u1_usage_state_is_leased_and_bounded() {
    let mut sb = sandbox();
    let fx = install(&sb);
    let usage = sb.pacer_home().join("usage");
    fs::create_dir_all(&usage).unwrap();
    fs::write(
        usage.join("cache.json"),
        r#"{"capturedAt":1,"value":{"n":1}}"#,
    )
    .unwrap();
    let dir = sb.pacer_home().join("test-seals");
    fs::create_dir_all(&dir).unwrap();
    let seal = |stores: Value| {
        fs::write(
            dir.join(format!("{ID}.json")),
            json!({"resources": {}, "stores": stores}).to_string(),
        )
        .unwrap();
    };
    let cache = json!({"id": "cache", "path": usage.join("cache.json").display().to_string(), "kind": "cache"});
    seal(json!([cache]));
    fx.requests(&[
        request(1, "capability.usage.state.begin", json!({"store": "cache"})),
        request(2, "capability.usage.state.begin", json!({"store": "cache"})),
        request(3, "capability.usage.state.begin", json!({"store": "other"})),
    ]);
    let service = serve(&mut sb);
    ok(
        &sb,
        &service,
        "plugin.enable",
        json!({"id": ID, "grant": true}),
    );
    let report = ok(&sb, &service, "plugin.doctor", json!({"id": ID}));
    assert_eq!(report["reports"][0]["ok"], true, "{report}");
    let answers = fx.answers();
    assert!(
        answers[0]["result"]["lease"]
            .as_str()
            .unwrap()
            .starts_with("lease-"),
        "{answers:?}"
    );
    assert!(
        answers[0]["result"]["bytes"].as_u64().unwrap() > 0,
        "{answers:?}"
    );
    assert_eq!(
        answers[1]["error"]["data"]["code"], "capability_denied",
        "one lease: {answers:?}"
    );
    assert_eq!(
        answers[2]["error"]["data"]["code"], "capability_denied",
        "{answers:?}"
    );

    // A store outside the home is never issued, and the seal that names it opens nothing.
    seal(json!([{"id": "escape", "path": "/etc/hosts", "kind": "cache"}]));
    fx.requests(&[request(
        1,
        "capability.usage.state.begin",
        json!({"store": "escape"}),
    )]);
    let report = ok(&sb, &service, "plugin.doctor", json!({"id": ID}));
    assert_eq!(report["reports"][0]["ok"], false, "{report}");
}

/// A usage reader that reads a file in ranges retries on `conflict`: a file that is not the
/// one it was shown is that, and not a denial (and not recorded as one).
#[test]
fn r1_a_range_read_of_a_changed_file_is_a_conflict() {
    let mut sb = sandbox();
    let fx = install(&sb);
    let home = sb.pacer_home().display().to_string();
    let cache = sb.pacer_home().join("cache");
    fs::create_dir_all(&cache).unwrap();
    fs::write(cache.join("a.json"), "{\"a\":1}").unwrap();
    let dir = sb.pacer_home().join("test-seals");
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join(format!("{ID}.json")),
        json!({"resources": {"reads": [{"path": format!("{home}/cache/a.json"), "kind": "file"}]}})
            .to_string(),
    )
    .unwrap();
    let path = format!("{home}/cache/a.json");
    fx.requests(&[
        request(
            1,
            "capability.fs.readRange",
            json!({"path": path, "offset": 0, "length": 4,
            "expected": {"size": 1, "inode": 1, "device": 1, "mtimeMs": 1.0}}),
        ),
        request(2, "capability.fs.read", json!({"path": path})),
    ]);
    let service = serve(&mut sb);
    ok(
        &sb,
        &service,
        "plugin.enable",
        json!({"id": ID, "grant": true}),
    );
    let report = ok(&sb, &service, "plugin.doctor", json!({"id": ID}));
    assert_eq!(report["reports"][0]["ok"], true, "{report}");
    let answers = fx.answers();
    assert_eq!(
        answers[0]["error"]["data"]["code"], "conflict",
        "{answers:?}"
    );
    assert!(
        answers[1]["result"].is_object(),
        "a conflict does not end the call: {answers:?}"
    );
}

/// A task folder outside the pacer worktrees is granted as recorded. When it has been replaced
/// by a link (here, to another task's worktree), the grant is refused and the plugin gets no
/// folder; the link is never followed.
#[test]
fn l1_a_task_folder_replaced_by_a_link_is_refused() {
    let mut sb = sandbox();
    let fx = install(&sb);
    let other = sb.pacer_home().join("worktrees/repo/other-task");
    fs::create_dir_all(&other).unwrap();
    fs::write(other.join("mine.txt"), "NOT YOURS").unwrap();
    // A folder of the repository's own checkout, outside pacer's data.
    let recorded = fs::canonicalize(sb.repo()).unwrap().join("sub-task");
    std::os::unix::fs::symlink(&other, &recorded).unwrap();
    let token = task_recorded_at(&sb, &recorded);
    fx.requests(&[request(1, "capability.fs.tree.roots", json!({}))]);
    fs::write(fx.dir.join("ans.txt"), "").unwrap();
    let service = serve(&mut sb);
    ok(
        &sb,
        &service,
        "plugin.enable",
        json!({"id": ID, "grant": true}),
    );
    let (status, reply) = call_as(
        &service,
        "plugin.tool.call",
        &token,
        &[],
        json!({"plugin": ID, "tool": "echo", "input": {}}),
    );
    assert_eq!(status, 403, "{reply}");
    assert_eq!(code(&reply), "capability_denied", "{reply}");
    assert!(
        fs::read_to_string(fx.dir.join("ans.txt"))
            .unwrap()
            .is_empty(),
        "the plugin was never asked"
    );
    // The same folder, a real directory outside the worktrees, is granted as recorded.
    fs::remove_file(&recorded).unwrap();
    fs::create_dir_all(&recorded).unwrap();
    let (_, reply) = call_as(
        &service,
        "plugin.tool.call",
        &token,
        &[],
        json!({"plugin": ID, "tool": "echo", "input": {}}),
    );
    assert_eq!(reply["result"]["isError"], false, "{reply}");
    let roots = &fx.answers()[0]["result"]["trees"];
    assert_eq!(
        roots[0]["path"],
        fs::canonicalize(&recorded).unwrap().display().to_string()
    );
}

/// A well-formed `X-Pacer-Session` that the service never issued is not the person: the caller
/// stays a planner, which cannot opt itself in.
#[test]
fn p1_a_forged_session_is_not_the_person() {
    let mut sb = sandbox();
    install(&sb);
    let real = person(&sb);
    let service = serve(&mut sb);
    ok(
        &sb,
        &service,
        "plugin.enable",
        json!({"id": ID, "grant": true}),
    );
    let forged = "cd".repeat(32);
    assert_ne!(forged, real);
    let (status, reply) = call_as(
        &service,
        "plugin.tool.allow",
        &service.token,
        &[("X-Pacer-Session", &forged)],
        json!({"plugin": ID, "allow": true}),
    );
    assert_eq!(status, 403, "{reply}");
    assert_eq!(code(&reply), "not_allowed", "{reply}");
    let (_, reply) = call_as(
        &service,
        "plugin.tool.list",
        &service.token,
        &[("X-Pacer-Session", &forged)],
        json!({}),
    );
    assert_eq!(reply["result"]["caller"], "planner", "{reply}");
    // The real session is the person, and only with the service's own credentials: the same
    // header with no bearer is refused at the door.
    let (status, reply) = call_as(
        &service,
        "plugin.tool.list",
        "",
        &[("X-Pacer-Session", &real)],
        json!({}),
    );
    assert_eq!(status, 401, "{reply}");
}

/// The app's own cookie, from its own origin, is the person.
#[test]
fn p2_the_apps_cookie_is_the_person() {
    let mut sb = sandbox();
    install(&sb);
    let session = person(&sb);
    let service = serve(&mut sb);
    ok(
        &sb,
        &service,
        "plugin.enable",
        json!({"id": ID, "grant": true}),
    );
    let cookie = format!("pacer_session={session}");
    let origin = format!("http://127.0.0.1:{}", service.port);
    let app = [
        ("Cookie", cookie.as_str()),
        ("Origin", origin.as_str()),
        ("X-Pacer-Client", "app"),
    ];
    let (status, reply) = call_as(&service, "plugin.tool.list", "", &app, json!({}));
    assert_eq!(status, 200, "{reply}");
    assert_eq!(reply["result"]["caller"], "user", "{reply}");
    let (status, reply) = call_as(
        &service,
        "plugin.tool.allow",
        "",
        &app,
        json!({"plugin": ID, "allow": true}),
    );
    assert_eq!(status, 200, "{reply}");
    // Without the app's own origin and client marker the cookie is refused outright.
    let (status, _) = call_as(
        &service,
        "plugin.tool.list",
        "",
        &[("Cookie", cookie.as_str())],
        json!({}),
    );
    assert_eq!(status, 403);
}

/// 4 (reworded): a stale revision is a conflict, and so is an action on a surface that already
/// has one in flight, and one past the plugin's rate. The wire has no epoch.
#[test]
fn a1_a_concurrent_or_excess_ui_action_is_a_conflict() {
    let mut sb = sandbox();
    let fx = install(&sb);
    let service = serve(&mut sb);
    ok(
        &sb,
        &service,
        "plugin.enable",
        json!({"id": ID, "grant": true}),
    );
    let stale = sb.http(
        &service,
        "plugin.ui.visibility",
        json!({"plugin": ID, "surface": "activity", "id": "main", "visible": false, "expect_rev": 99}),
    );
    assert_eq!(code(&stale.json()), "conflict", "{}", stale.body);

    let action = |n: u32| {
        json!({"plugin": ID, "surface": "activity", "id": "main", "action": "run",
            "context": {"route": "overview", "theme": "light"}, "requestId": format!("r{n}")})
    };
    fs::write(fx.dir.join("slow"), "").unwrap();
    let (first, second) = std::thread::scope(|scope| {
        let a =
            scope.spawn(|| call_as(&service, "plugin.ui.action", &service.token, &[], action(1)));
        // The second action goes out once the plugin holds the first, not after a guess.
        assert!(
            sb.wait_until(Duration::from_secs(30), || fx
                .dir
                .join("action-started")
                .exists()),
            "the first action never reached the plugin"
        );
        let b = call_as(&service, "plugin.ui.action", &service.token, &[], action(2));
        (a.join().unwrap(), b)
    });
    assert_eq!(first.0, 200, "{}", first.1);
    assert_eq!(first.1["result"]["result"], "done", "{}", first.1);
    assert_eq!(second.0, 409, "{}", second.1);
    assert_eq!(code(&second.1), "conflict", "{}", second.1);
    assert!(
        second.1["error"]["message"]
            .as_str()
            .unwrap()
            .contains("in flight")
    );

    // Ten actions a minute: the refused one did not count, the finished one did.
    fs::remove_file(fx.dir.join("slow")).unwrap();
    for n in 3..12 {
        let (status, reply) = call_as(&service, "plugin.ui.action", &service.token, &[], action(n));
        assert_eq!(status, 200, "{n}: {reply}");
    }
    let (status, reply) = call_as(
        &service,
        "plugin.ui.action",
        &service.token,
        &[],
        action(12),
    );
    assert_eq!(status, 409, "{reply}");
    assert_eq!(code(&reply), "conflict", "{reply}");
}
