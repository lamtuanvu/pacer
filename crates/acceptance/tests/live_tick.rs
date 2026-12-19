#![cfg(feature = "test-seams")]
#![allow(clippy::unwrap_used, clippy::expect_used)]
//! M3 A6b scenarios, with the core off: messages for a live interactive session (a native
//! conversation on a real PTY host) are typed into it between turns by the service's poll. The
//! stub agent only echoes its terminal input to `typed.log`; the test plays the agent's hooks by
//! writing `session-status.json`. Policy is asked before every delivery (a veto types nothing);
//! `HOME` and `PACER_HOME` are temporary; the login shell is never read (`PACER_LOGIN_ENV=off`).
use pacer_acceptance::{Opts, Sandbox, Service};
use serde_json::{Value, json};
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    time::Duration,
};

const STRATEGY: &str = "planner: codex\naccounts:\n  claude: {kind: claude}\n  codex: {kind: codex}\nrunners:\n  claude-code: {}\nrouting:\n  - default: [claude-code]\n";
const PLUGIN: &str = "fx-policy";
const WAIT: Duration = Duration::from_secs(60);

const DRIVER: &str = r#"#!/bin/sh
reply() { printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$1" "$2"; }
while IFS= read -r line; do
  id=$(printf '%s' "$line" | grep -o '"id":[0-9][0-9]*' | head -1 | cut -d: -f2)
  case "$line" in
    *'"method":"plugin.hello"'*)
      reply "$id" "{\"id\":\"$PACER_PLUGIN_ID\",\"version\":\"1.0.0\",\"protocol\":\"$PACER_PLUGIN_PROTOCOL\",\"contributes\":[\"policy\"],\"features\":[\"policyObservations\",\"policyRedactionMetadata\"]}";;
    *'"method":"policy.before"'*)
      printf '%s\n' "$line" >> all.txt
      reply "$id" "$(cat verdict.txt 2>/dev/null || echo '{"verdict":"allow"}')";;
    *) reply "$id" '{}';;
  esac
done
"#;

fn sandbox() -> Sandbox {
    let mut opts = Opts::core_off();
    opts.strategy_yaml = Some(STRATEGY.into());
    let mut sb = Sandbox::new(opts);
    let root = sb.home().parent().unwrap().to_path_buf();
    let tmp = root.join("t");
    fs::create_dir_all(&tmp).unwrap();
    sb.set_env("TMPDIR", &tmp.display().to_string());
    sb.set_env("PACER_LOGIN_ENV", "off");
    for name in [
        "osascript",
        "notify-send",
        "open",
        "claude",
        "codex",
        "opencode",
        "grok",
        "cursor",
    ] {
        let path = root.join("stubs").join(name);
        fs::write(&path, "#!/bin/sh\nexit 97\n").unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let cli = root.join("stubs/claude");
    fs::write(
        &cli,
        r#"#!/bin/sh
case "$1" in
 --version) echo 'Claude Code 2.0.0'; exit 0 ;;
 --help) echo '--session-id --resume --add-dir --model --settings'; exit 0 ;;
esac
printf 'first-conversation-output\n'
exec /bin/cat >> "$PACER_RUN_DIR/typed.log"
"#,
    )
    .unwrap();
    sb
}

fn result(sb: &Sandbox, s: &Service, op: &str, p: Value) -> Value {
    let reply = sb.http(s, op, p);
    assert_eq!(reply.status, 200, "{op}: {}", reply.body);
    let json = reply.json();
    assert!(json.get("error").is_none(), "{op}: {json}");
    json["result"].clone()
}

fn stored(sb: &Sandbox, id: &str) -> Value {
    pacer_store::TaskStore::open(sb.pacer_home())
        .ok()
        .and_then(|mut store| store.read(id).ok().flatten())
        .unwrap_or(Value::Null)
}

fn message(sb: &Sandbox, id: &str) -> Value {
    pacer_store::TaskStore::open(sb.pacer_home())
        .ok()
        .and_then(|mut store| pacer_store::messages::get(&mut store, id).ok().flatten())
        .unwrap_or(Value::Null)
}

/// A running conversation on a real PTY host; the agent is working until `status` says otherwise.
fn conversation(sb: &Sandbox, service: &Service) -> (String, PathBuf) {
    let draft = result(sb, service, "session.draft.create", json!({}));
    let created = result(
        sb,
        service,
        "session.create",
        json!({"request_id": "live-one", "draftId": draft["id"], "request": "wait for messages",
            "repo": sb.repo(), "executor": "claude-code",
            "workspace": {"mode": "current", "path": sb.repo()}, "attachments": []}),
    );
    let id = created["task_id"].as_str().unwrap().to_owned();
    let dir = PathBuf::from(stored(sb, &id)["run"]["dir"].as_str().unwrap());
    assert!(sb.wait_until(WAIT, || dir.join("interactive.json").exists()
        && dir.join("session.sock.path").exists() | dir.join("session.sock").exists()));
    // The sender is the conversation's parent, as a delegating planner is for a delegated task.
    let mut store = pacer_store::TaskStore::open(sb.pacer_home()).unwrap();
    store
        .update_current(&id, 1.0, |t| {
            t["origin"] = json!("external:local");
            Ok(())
        })
        .unwrap();
    status(&dir, "running", 0);
    (id, dir)
}

/// The agent's hook: a report with a modification time `ahead` seconds from now.
fn status(dir: &Path, status: &str, ahead: u64) {
    let path = dir.join("session-status.json");
    let at = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    fs::write(
        &path,
        json!({"status": status, "summary": "s", "at": at}).to_string(),
    )
    .unwrap();
    let when = std::time::SystemTime::now() + Duration::from_secs(ahead);
    fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(when)
        .unwrap();
}

fn typed(dir: &Path) -> String {
    fs::read_to_string(dir.join("typed.log")).unwrap_or_default()
}

fn send(sb: &Sandbox, service: &Service, id: &str, body: &str) -> Value {
    result(
        sb,
        service,
        "msg.send",
        json!({"to": format!("task:{id}"), "body": body}),
    )
}

/// Stops the PTY host a test started, by the pid it recorded.
struct Host(PathBuf);
impl Drop for Host {
    fn drop(&mut self) {
        use nix::{
            sys::signal::{Signal, kill},
            unistd::Pid,
        };
        let pid = fs::read_to_string(self.0.join("pid"))
            .ok()
            .and_then(|p| p.trim().parse::<i32>().ok());
        let ours = pid.is_some_and(|pid| {
            std::process::Command::new("/bin/ps")
                .args(["-ww", "-p", &pid.to_string(), "-o", "command="])
                .output()
                .is_ok_and(|o| {
                    String::from_utf8_lossy(&o.stdout)
                        .contains(&format!("_session {}", self.0.display()))
                })
        });
        if let (true, Some(pid)) = (ours, pid) {
            let _ = kill(Pid::from_raw(pid), Signal::SIGTERM);
        }
    }
}

fn install(sb: &Sandbox) -> PathBuf {
    let root = sb.pacer_home().join("plugins");
    let dir = root.join(PLUGIN);
    fs::create_dir_all(&dir).unwrap();
    for path in [&root, &dir] {
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let manifest = json!({"id": PLUGIN, "version": "1.0.0", "publisher": "fixture", "host": ">=1.13.0",
        "tier": "free", "reentrant": false, "entry": "run.sh",
        "capabilities": [{"name": "log"}], "contributes": {"policy": {}}});
    fs::write(dir.join("pacer-plugin.json"), manifest.to_string()).unwrap();
    fs::set_permissions(
        dir.join("pacer-plugin.json"),
        fs::Permissions::from_mode(0o644),
    )
    .unwrap();
    fs::write(dir.join("run.sh"), DRIVER).unwrap();
    fs::set_permissions(dir.join("run.sh"), fs::Permissions::from_mode(0o755)).unwrap();
    dir
}

#[test]
fn l1_messages_wait_while_the_agent_works_then_one_quiet_turn_types_them_in_order() {
    let sb = sandbox();
    let service = sb.serve_ready();
    let (id, dir) = conversation(&sb, &service);
    let _host = Host(dir.clone());
    let sent: Vec<Value> = ["first note", "second note", "third note"]
        .iter()
        .map(|body| send(&sb, &service, &id, body))
        .collect();
    for reply in &sent {
        assert_eq!(reply["delivery"], "live", "{reply}");
    }
    // Mid-turn: several polls pass and nothing is typed.
    std::thread::sleep(Duration::from_secs(5));
    assert!(typed(&dir).is_empty());
    for reply in &sent {
        assert_eq!(
            message(&sb, reply["message"]["id"].as_str().unwrap())["status"],
            "pending"
        );
    }
    status(&dir, "turn-ended", 0);
    assert!(
        sb.wait_until(WAIT, || typed(&dir).contains("third note")),
        "typed: {:?}",
        typed(&dir)
    );
    let text = typed(&dir);
    let at = |s: &str| text.find(s).unwrap();
    assert!(
        at("first note") < at("second note") && at("second note") < at("third note"),
        "{text}"
    );
    assert_eq!(
        text.matches("You are continuing pacer task").count(),
        1,
        "{text}"
    );
    assert!(!text.contains("runs headless"), "{text}");
    assert!(
        sb.wait_until(WAIT, || stored(&sb, &id)["liveTurn"]["id"]
            == format!("{id}#live.1")),
        "{}",
        stored(&sb, &id)
    );
    for reply in &sent {
        assert_eq!(
            message(&sb, reply["message"]["id"].as_str().unwrap())["status"],
            "delivered"
        );
    }
    // Quiet admission: nothing was held or reported to a sender on the way.
    let log = sb
        .http(&service, "msg.log", json!({"task": id}))
        .json()
        .to_string();
    assert!(!log.contains("[held]"), "{log}");
}

#[test]
fn l2_a_message_during_a_live_turn_waits_and_the_finished_turn_reports_once() {
    let sb = sandbox();
    let service = sb.serve_ready();
    let (id, dir) = conversation(&sb, &service);
    let _host = Host(dir.clone());
    status(&dir, "turn-ended", 0);
    send(&sb, &service, &id, "hello");
    assert!(sb.wait_until(WAIT, || stored(&sb, &id)["liveTurn"].is_object()));
    let turn = stored(&sb, &id)["liveTurn"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    // In flight, even though the status still reads turn-ended: the next message waits.
    let late = send(&sb, &service, &id, "and one more");
    std::thread::sleep(Duration::from_secs(5));
    assert!(!typed(&dir).contains("and one more"));
    assert_eq!(
        message(&sb, late["message"]["id"].as_str().unwrap())["status"],
        "pending"
    );
    // The agent ends its turn with a reply: it is reported once, the turn is cleared and the
    // waiting message is typed as the next live turn.
    fs::write(dir.join("transcript-report.md"), "Checked it; all good.").unwrap();
    status(&dir, "turn-ended", 120);
    assert!(
        sb.wait_until(WAIT, || typed(&dir).contains("and one more")),
        "typed: {:?}",
        typed(&dir)
    );
    let reports = |to: &str| {
        let mut store = pacer_store::TaskStore::open(sb.pacer_home()).unwrap();
        pacer_store::messages::inbox(&mut store, to, false, None).unwrap()
    };
    let reported: Vec<Value> = reports("external:local")
        .into_iter()
        .filter(|m| m["kind"] == "report")
        .collect();
    assert_eq!(reported.len(), 1, "{reported:?}");
    assert_eq!(reported[0]["requestId"], format!("report:{turn}"));
    assert!(
        reported[0]["body"]
            .as_str()
            .unwrap()
            .contains("Checked it; all good.")
    );
    assert!(sb.wait_until(WAIT, || stored(&sb, &id)["liveTurn"]["id"]
        == format!("{id}#live.2")));
}

#[test]
fn l3_a_policy_veto_types_nothing_tells_the_sender_once_and_a_later_allow_delivers() {
    let sb = sandbox();
    let plugin = install(&sb);
    fs::write(
        plugin.join("verdict.txt"),
        r#"{"verdict":"veto","reason":"not today"}"#,
    )
    .unwrap();
    let service = sb.serve_ready();
    // A conversation cannot be created under a policy plugin yet; the policy closes after it runs.
    let (id, dir) = conversation(&sb, &service);
    let _host = Host(dir.clone());
    fs::write(
        sb.pacer_home().join("strategy.yaml"),
        format!("{STRATEGY}plugins:\n  policy:\n    mode: closed\n"),
    )
    .unwrap();
    let reply = sb.http(
        &service,
        "plugin.enable",
        json!({"id": PLUGIN, "grant": true}),
    );
    assert_eq!(reply.status, 200, "{}", reply.body);
    status(&dir, "turn-ended", 0);
    let sent = send(&sb, &service, &id, "please");
    assert_eq!(sent["delivery"], "held", "{sent}");
    assert_eq!(sent["hold"]["reason"], "not today");
    // The poll asks again on every tick and keeps refusing: still nothing typed, still one report.
    std::thread::sleep(Duration::from_secs(6));
    assert!(typed(&dir).is_empty());
    assert_eq!(
        message(&sb, sent["message"]["id"].as_str().unwrap())["status"],
        "pending"
    );
    let log = sb
        .http(&service, "msg.log", json!({"task": id}))
        .json()
        .to_string();
    assert_eq!(log.matches("[held]").count(), 1, "{log}");
    let asked = fs::read_to_string(plugin.join("all.txt")).unwrap();
    assert!(asked.contains("\"decision\":\"delegate\""), "{asked}");
    fs::write(plugin.join("verdict.txt"), r#"{"verdict":"allow"}"#).unwrap();
    assert!(
        sb.wait_until(WAIT, || typed(&dir).contains("please")),
        "typed: {:?}",
        typed(&dir)
    );
    assert_eq!(
        message(&sb, sent["message"]["id"].as_str().unwrap())["status"],
        "delivered"
    );
}

#[test]
fn l4_an_ended_session_keeps_the_message_pending_and_says_so() {
    let sb = sandbox();
    let service = sb.serve_ready();
    let (id, dir) = conversation(&sb, &service);
    let _host = Host(dir.clone());
    status(&dir, "turn-ended", 0);
    // The agent exits on its own: the conversation ends as done or failed, which still takes messages.
    let host: i64 = fs::read_to_string(dir.join("pid"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let table = std::process::Command::new("/bin/ps")
        .args(["-axo", "pid=,ppid="])
        .output()
        .unwrap();
    let child = String::from_utf8_lossy(&table.stdout)
        .lines()
        .filter_map(|l| {
            let mut f = l.split_whitespace().map(|n| n.parse::<i64>().ok());
            Some((f.next()??, f.next()??))
        })
        .find_map(|(pid, ppid)| (ppid == host).then_some(pid))
        .expect("the agent is a child of the host");
    nix::sys::signal::kill(
        nix::unistd::Pid::from_raw(child as i32),
        nix::sys::signal::Signal::SIGTERM,
    )
    .unwrap();
    assert!(
        sb.wait_until(WAIT, || stored(&sb, &id)["state"] != "running"),
        "{}",
        stored(&sb, &id)
    );
    let reply = send(&sb, &service, &id, "too late");
    assert_eq!(reply["delivery"], "live_unavailable", "{reply}");
    std::thread::sleep(Duration::from_secs(4));
    assert!(!typed(&dir).contains("too late"));
    assert_eq!(
        message(&sb, reply["message"]["id"].as_str().unwrap())["status"],
        "pending"
    );
}

fn frame(kind: u8, body: &Value) -> Vec<u8> {
    let data = body.to_string().into_bytes();
    let mut out = vec![kind];
    out.extend((data.len() as u32).to_be_bytes());
    out.extend(data);
    out
}

fn read_frame(s: &mut std::os::unix::net::UnixStream) -> Option<(u8, Vec<u8>)> {
    use std::io::Read;
    let mut head = [0u8; 5];
    s.read_exact(&mut head).ok()?;
    let mut data = vec![0u8; u32::from_be_bytes(head[1..5].try_into().ok()?) as usize];
    s.read_exact(&mut data).ok()?;
    Some((head[0], data))
}

/// A stand-in session host the run directory points at; it records what is typed and how many
/// clients connected.
#[derive(Clone, Copy)]
enum Stub {
    /// Protocol 1.1: control is taken and released.
    Legacy,
    /// Protocol 1.2 that grants the window, then drops the connection on the first input.
    DropsOnInput,
}

fn stub_host(
    sb: &Sandbox,
    dir: &Path,
    kind: Stub,
) -> (
    std::sync::Arc<std::sync::Mutex<Vec<u8>>>,
    std::sync::Arc<std::sync::atomic::AtomicUsize>,
) {
    use std::io::Write;
    use std::sync::{Arc, Mutex, atomic::AtomicUsize, atomic::Ordering};
    let path = sb.home().parent().unwrap().join("t/stub.sock");
    let _ = fs::remove_file(&path);
    let listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
    fs::write(dir.join("session.sock.path"), path.display().to_string()).unwrap();
    let typed = Arc::new(Mutex::new(Vec::new()));
    let clients = Arc::new(AtomicUsize::new(0));
    let (bytes, count) = (typed.clone(), clients.clone());
    std::thread::spawn(move || {
        for mut s in listener.incoming().flatten() {
            count.fetch_add(1, Ordering::SeqCst);
            while let Some((kind_byte, data)) = read_frame(&mut s) {
                let body: Value = serde_json::from_slice(&data).unwrap_or(Value::Null);
                let reply = |s: &mut std::os::unix::net::UnixStream, k: u8, b: Value| {
                    let _ = s.write_all(&frame(k, &b));
                };
                match (kind, kind_byte) {
                    (Stub::Legacy, 1) => {
                        reply(&mut s, 5, json!({"controller": null, "versions": [1, 1]}))
                    }
                    (Stub::DropsOnInput, 1) => {
                        reply(&mut s, 5, json!({"controller": null, "versions": [2, 2]}))
                    }
                    (_, 8) => reply(&mut s, 5, json!({"controller": "cli:pacer", "you": true})),
                    (_, 9) => reply(&mut s, 5, json!({"controller": null, "you": false})),
                    (Stub::DropsOnInput, 13) if body["done"] != true && body["cancel"] != true => {
                        reply(&mut s, 14, json!({}))
                    }
                    (Stub::DropsOnInput, 10) => break,
                    (_, 10) => bytes.lock().unwrap().extend_from_slice(&data),
                    _ => {}
                }
            }
        }
    });
    (typed, clients)
}

#[test]
fn l5_a_viewer_with_unsent_input_blocks_typing_until_it_submits() {
    use std::io::Write;
    let sb = sandbox();
    let service = sb.serve_ready();
    let (id, dir) = conversation(&sb, &service);
    let _host = Host(dir.clone());
    let sock = fs::read_to_string(dir.join("session.sock.path"))
        .map(PathBuf::from)
        .unwrap_or_else(|_| dir.join("session.sock"));
    let mut viewer = std::os::unix::net::UnixStream::connect(sock).unwrap();
    for bytes in [
        frame(
            1,
            &json!({"v": 1, "client": "cli", "label": "viewer", "versions": [1, 2]}),
        ),
        frame(8, &json!({})),
    ] {
        viewer.write_all(&bytes).unwrap();
    }
    // The person has typed a line and not sent it (the terminal holds it until a newline).
    let mut draft = vec![10u8];
    draft.extend(5u32.to_be_bytes());
    draft.extend(b"draft");
    viewer.write_all(&draft).unwrap();
    assert!(
        sb.wait_until(WAIT, || dir.join("session.input").exists()),
        "the host never saw the input"
    );
    status(&dir, "turn-ended", 0);
    let sent = send(&sb, &service, &id, "wait for the viewer");
    assert!(
        sb.wait_until(WAIT, || stored(&sb, &id)["liveError"]["message"]
            .as_str()
            .is_some_and(|m| m.contains("Not delivered"))),
        "{}",
        stored(&sb, &id)
    );
    assert!(
        !typed(&dir).contains("You are continuing"),
        "{:?}",
        typed(&dir)
    );
    assert_eq!(
        message(&sb, sent["message"]["id"].as_str().unwrap())["status"],
        "pending"
    );
    assert!(stored(&sb, &id)["liveTurn"].is_null());
    // The person sends the line: the next poll types the message.
    let mut enter = vec![10u8];
    enter.extend(1u32.to_be_bytes());
    enter.push(b'\r');
    viewer.write_all(&enter).unwrap();
    assert!(
        sb.wait_until(WAIT, || typed(&dir).contains("wait for the viewer")),
        "typed: {:?}",
        typed(&dir)
    );
}

#[test]
fn l6_a_long_body_goes_to_a_run_dir_file_and_only_a_short_prompt_is_typed() {
    use std::os::unix::fs::MetadataExt;
    let sb = sandbox();
    let service = sb.serve_ready();
    let (id, dir) = conversation(&sb, &service);
    let _host = Host(dir.clone());
    status(&dir, "turn-ended", 0);
    let long = "y".repeat(40 * 1024);
    send(&sb, &service, &id, &long);
    assert!(
        sb.wait_until(WAIT, || typed(&dir).contains("Read the new messages in")),
        "typed: {:?}",
        typed(&dir)
    );
    assert!(typed(&dir).len() < 2048, "{}", typed(&dir).len());
    let spilled: Vec<PathBuf> = fs::read_dir(&dir)
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("messages-") && n.ends_with(".md"))
        })
        .collect();
    assert_eq!(spilled.len(), 1, "{spilled:?}");
    assert!(fs::read_to_string(&spilled[0]).unwrap().contains(&long));
    assert_eq!(fs::metadata(&spilled[0]).unwrap().mode() & 0o777, 0o600);
}

#[test]
fn l7_a_1_1_host_is_driven_with_take_and_release() {
    let sb = sandbox();
    let service = sb.serve_ready();
    let (id, dir) = conversation(&sb, &service);
    let _host = Host(dir.clone());
    let (typed_bytes, _) = stub_host(&sb, &dir, Stub::Legacy);
    status(&dir, "turn-ended", 0);
    let sent = send(&sb, &service, &id, "legacy note");
    assert!(
        sb.wait_until(WAIT, || String::from_utf8_lossy(
            &typed_bytes.lock().unwrap()
        )
        .contains("legacy note")),
        "stored: {}",
        stored(&sb, &id)
    );
    assert!(sb.wait_until(WAIT, || stored(&sb, &id)["liveTurn"]["id"]
        == format!("{id}#live.1")));
    assert_eq!(
        message(&sb, sent["message"]["id"].as_str().unwrap())["status"],
        "delivered"
    );
}

#[test]
fn l8_input_that_may_have_reached_the_agent_is_never_resent() {
    let sb = sandbox();
    let service = sb.serve_ready();
    let (id, dir) = conversation(&sb, &service);
    let _host = Host(dir.clone());
    let (_, clients) = stub_host(&sb, &dir, Stub::DropsOnInput);
    status(&dir, "turn-ended", 0);
    let sent = send(&sb, &service, &id, "maybe typed");
    assert!(
        sb.wait_until(WAIT, || stored(&sb, &id)["liveError"]["message"]
            .as_str()
            .is_some_and(|m| m.contains("was not resent"))),
        "{}",
        stored(&sb, &id)
    );
    let status_of = message(&sb, sent["message"]["id"].as_str().unwrap())["status"].clone();
    assert_ne!(status_of, "pending", "{status_of}");
    // Further polls do not connect again.
    std::thread::sleep(Duration::from_secs(6));
    assert_eq!(clients.load(std::sync::atomic::Ordering::SeqCst), 1);
}
