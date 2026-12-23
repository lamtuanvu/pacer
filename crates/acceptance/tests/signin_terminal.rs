#![allow(clippy::unwrap_used)]
//! M3 A8 scenarios over the real binary, core off: `account.signin` opens the login (and the
//! interactive flows) in a terminal natively. Agents are stub scripts first on `PATH`; no real
//! `claude`, `codex`, terminal app or the maintainer's tmux runs. The terminal app is a recording
//! `x-terminal-emulator` stub, tmux is a recorder or a private server on a temp socket.
//!
//! The app (cookie) door is what picks the built-in terminal: those scenarios send the op with
//! the app's session cookie, origin and client marker, as the desktop app does.
use pacer_acceptance::{Opts, Recipe, Sandbox, Service};
use serde_json::{Value, json};
use std::{fs, os::unix::fs::PermissionsExt, path::PathBuf, time::Duration};

const STRATEGY: &str = "planner: claude-code\naccounts:\n  claude: {kind: claude, usage: quota}\n  codex: {kind: codex}\n  ep: {kind: endpoint, base_url: \"http://127.0.0.1:9/v1\", usage: unmetered}\nrunners:\n  claude-code: {}\n  codex: {}\nrouting:\n  - default: [codex]\n";

fn root(sb: &Sandbox) -> PathBuf {
    sb.home().parent().unwrap().to_path_buf()
}

fn sandbox() -> Sandbox {
    let mut sb = Sandbox::new(Opts::core_off());
    let tmp = root(&sb).join("t");
    fs::create_dir_all(&tmp).unwrap();
    sb.set_env("TMPDIR", &tmp.to_string_lossy());
    sb.set_env("PACER_LOGIN_ENV", "off");
    app_session(&sb);
    fs::write(sb.pacer_home().join("strategy.yaml"), STRATEGY).unwrap();
    sb.stub("codex", Recipe::Ok);
    // No real terminal app or tmux: both fail until a scenario installs a recorder.
    for name in ["x-terminal-emulator", "tmux", "open"] {
        sb.stub_script(name, "#!/bin/sh\nexit 97\n");
        // The stub is what the service's PATH finds, not `/usr/bin/open` and the real Terminal.
        assert_eq!(sb.run_on_path(name, &[]).code, 97, "{name} is not the stub");
    }
    sb
}

fn put(sb: &Sandbox, name: &str, body: &str) {
    sb.stub_script(name, &format!("#!/bin/sh\n{body}"));
}

/// A stub login for `codex`: records its folder and argv, prints a line, and writes the
/// credentials file a real login would.
fn login_stub(sb: &Sandbox, hold: &str) -> (PathBuf, PathBuf) {
    let env = root(sb).join("login.env");
    let argv = root(sb).join("login.argv");
    put(
        sb,
        "codex",
        &format!(
            "printf '%s' \"$CODEX_HOME\" > '{env}'\nprintf '%s\\n' \"$@\" > '{argv}'\necho SIGNIN-OUTPUT-LINE\n{hold}\nmkdir -p \"$CODEX_HOME\" && echo '{{}}' > \"$CODEX_HOME/auth.json\"\nexit 0\n",
            env = env.display(),
            argv = argv.display()
        ),
    );
    (env, argv)
}

const SESSION: &str = "abababababababababababababababababababababababababababababababab";

/// Registers the app's session (the hash of its cookie value) in the sandbox home.
fn app_session(sb: &Sandbox) {
    use sha2::{Digest, Sha256};
    let dir = sb.pacer_home().join("app");
    fs::create_dir_all(&dir).unwrap();
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
    let hash: String = Sha256::digest(SESSION.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let file = dir.join("sessions.json");
    fs::write(
        &file,
        json!([{"hash": hash, "expiresAt": 4_000_000_000.0}]).to_string(),
    )
    .unwrap();
    fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
}

/// `account.signin` as the desktop app sends it: session cookie, its own origin and client
/// marker, no bearer token.
fn app_call(service: &Service, params: Value) -> (u16, Value) {
    use std::io::{Read, Write};
    let body = params.to_string();
    let head = format!(
        "POST /v3/ops/account.signin HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nCookie: pacer_session={SESSION}\r\nOrigin: http://127.0.0.1:{port}\r\nX-Pacer-Client: app\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
        body.len(),
        port = service.port
    );
    let mut stream = std::net::TcpStream::connect(("127.0.0.1", service.port)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(60)))
        .unwrap();
    stream.write_all(head.as_bytes()).unwrap();
    stream.write_all(body.as_bytes()).unwrap();
    let mut raw = String::new();
    stream.read_to_string(&mut raw).unwrap();
    let status = raw.split(' ').nth(1).unwrap().parse().unwrap();
    let json = raw.split("\r\n\r\n").nth(1).unwrap_or("");
    let start = json.find('{').unwrap_or(0);
    let end = json.rfind('}').map_or(json.len(), |e| e + 1);
    (
        status,
        serde_json::from_str(&json[start..end]).unwrap_or(Value::Null),
    )
}

fn app_ok(service: &Service, params: Value) -> Value {
    let (status, body) = app_call(service, params);
    assert_eq!(status, 200, "{body}");
    body["result"].clone()
}

fn call(sb: &Sandbox, service: &Service, params: Value) -> (u16, Value) {
    let reply = sb.http(service, "account.signin", params);
    (reply.status, reply.json())
}

fn ok(sb: &Sandbox, service: &Service, params: Value) -> Value {
    let (status, body) = call(sb, service, params);
    assert_eq!(status, 200, "{body}");
    body["result"].clone()
}

fn waits(sb: &Sandbox, what: &str, check: impl FnMut() -> bool) {
    assert!(
        sb.wait_until(Duration::from_secs(20), check),
        "timed out waiting for {what}"
    );
}

fn terminal(sb: &Sandbox, service: &Service, id: &str) -> Value {
    let list = sb.http(service, "terminal.list", json!({})).json();
    list["result"]
        .as_array()
        .and_then(|l| l.iter().find(|t| t["id"] == id).cloned())
        .unwrap_or(Value::Null)
}

fn refreshes(sb: &Sandbox) -> usize {
    sb.stderr_lines()
        .iter()
        .filter(|l| l.contains("account.signin: usage refresh of codex"))
        .count()
}

fn no_core_reach(sb: &Sandbox) {
    assert!(
        sb.core_skips().iter().all(|s| !s.contains("account")),
        "{:?}",
        sb.core_skips()
    );
}

/// The built-in terminal: the login runs in the S5.5 terminal with its folder in the
/// environment, the output reaches the terminal, the exit is recorded, and the usage refresh
/// fires at the exit (not at the 120 s delay).
#[test]
fn s1_the_builtin_terminal_runs_the_login_and_refreshes_at_exit() {
    let sb = sandbox();
    let (env, argv) = login_stub(&sb, "sleep 1");
    let service = sb.serve();
    let home = sb.home().display().to_string();
    let reply = app_ok(&service, json!({"name": "codex"}));
    assert_eq!(reply["opened"], true, "{reply}");
    assert_eq!(reply["target"], "builtin");
    // As in TypeScript, the built-in terminal's `command` is the argv alone.
    assert_eq!(reply["command"], "codex login");
    let id = reply["terminalId"].as_str().unwrap().to_owned();
    assert_eq!(terminal(&sb, &service, &id)["kind"], "action");
    assert_eq!(terminal(&sb, &service, &id)["title"], "Sign in to codex");
    waits(&sb, "the login to run", || env.exists() && argv.exists());
    assert_eq!(fs::read_to_string(&env).unwrap(), format!("{home}/.codex"));
    assert_eq!(fs::read_to_string(&argv).unwrap(), "login\n");
    waits(&sb, "the terminal to exit", || {
        let t = terminal(&sb, &service, &id);
        t["live"] == false && t["exit"].is_number()
    });
    assert_eq!(terminal(&sb, &service, &id)["exit"], 0);
    // The terminal's own output: the session log holds what the login printed.
    let dir = sb.pacer_home().join("terminals").join(&id);
    let printed = fs::read_dir(&dir).unwrap().flatten().any(|e| {
        fs::read(e.path()).is_ok_and(|b| String::from_utf8_lossy(&b).contains("SIGNIN-OUTPUT-LINE"))
    });
    assert!(printed, "no output of the login in {dir:?}");
    assert!(sb.home().join(".codex/auth.json").exists());
    // One refresh, at the exit; the 120 s delayed refresh has not come due.
    waits(&sb, "the exit refresh", || refreshes(&sb) == 1);
    std::thread::sleep(Duration::from_secs(2));
    assert_eq!(refreshes(&sb), 1, "{:?}", sb.stderr_lines());
    no_core_reach(&sb);
}

/// A request id makes the open idempotent: the same id answers the same terminal, a reused id
/// with a different account is a conflict.
#[test]
fn s2_a_request_id_makes_the_builtin_open_idempotent() {
    let sb = sandbox();
    login_stub(&sb, "sleep 30");
    let service = sb.serve();
    let rid = "123e4567-e89b-42d3-a456-426614174000";
    let first = app_ok(&service, json!({"name": "codex", "request_id": rid}));
    let again = app_ok(&service, json!({"name": "codex", "request_id": rid}));
    assert_eq!(first["terminalId"], again["terminalId"], "{first} {again}");
    let (status, body) = app_call(&service, json!({"name": "claude", "request_id": rid}));
    assert!(status >= 400, "{body}");
    assert_eq!(body["error"]["code"], "conflict", "{body}");
    let id = first["terminalId"].as_str().unwrap();
    let rev = terminal(&sb, &service, id)["rev"].clone();
    sb.http(
        &service,
        "terminal.close",
        json!({"id": id, "expect_rev": rev}),
    );
}

/// The interactive flows run `pacer account add`, `runner add` and `init` in the built-in
/// terminal, with the worktree informational and the Orca link refused.
#[test]
fn s3_interactive_flows_run_the_pacer_command_in_the_builtin_terminal() {
    let sb = sandbox();
    let argv = root(&sb).join("pacer.argv");
    put(
        &sb,
        "pacer-stub",
        &format!("printf '%s\\n' \"$@\" >> '{}'\nexit 0\n", argv.display()),
    );
    let bin = sb.stubs_dir().join("pacer-stub");
    let mut sb = sb;
    sb.set_env("PACER_BIN", &bin.to_string_lossy());
    let service = sb.serve();
    for (kind, words) in [
        ("account-add", "account\nadd\n"),
        ("runner-add", "runner\nadd\n"),
        ("init", "init\n"),
    ] {
        fs::write(&argv, "").unwrap();
        let reply = app_ok(&service, json!({"interactive": kind, "worktree": "/w"}));
        assert_eq!(reply["opened"], true, "{reply}");
        assert_eq!(reply["target"], "builtin");
        let id = reply["terminalId"].as_str().unwrap();
        assert_eq!(terminal(&sb, &service, id)["title"], "pacer settings");
        waits(&sb, kind, || fs::read_to_string(&argv).unwrap() == words);
    }
    let (status, body) = app_call(&service, json!({"interactive": "account-add-orca"}));
    assert!(status >= 400, "{body}");
    assert_eq!(body["error"]["code"], "not_allowed");
    assert_eq!(body["error"]["message"], "orca not available in this build");
    // No reply refresh and no sign-in watch for an interactive flow.
    std::thread::sleep(Duration::from_secs(1));
    assert_eq!(refreshes(&sb), 0);
    no_core_reach(&sb);
}

/// The terminal app target (Linux: `x-terminal-emulator -e <launch script>`, macOS: `open -a
/// Terminal <launch script>`): the stub terminal runs the private launch script, which runs the
/// login with its folder in the environment.
#[test]
fn s4_the_terminal_app_runs_the_launch_script() {
    let (terminal, before): (_, &[&str]) = if cfg!(target_os = "macos") {
        ("open", &["-a", "Terminal"])
    } else {
        ("x-terminal-emulator", &["-e"])
    };
    let mut sb = sandbox();
    // Otherwise a Mac with iTerm or Ghostty picks that.
    sb.set_env("TERM_PROGRAM", "Apple_Terminal");
    let (env, argv) = login_stub(&sb, "");
    let seen = root(&sb).join("terminal.argv");
    put(
        &sb,
        terminal,
        &format!(
            "printf '%s\\n' \"$@\" > '{}'\nshift {}\nexec \"$@\"\n",
            seen.display(),
            before.len()
        ),
    );
    let service = sb.serve();
    let home = sb.home().display().to_string();
    for target in [json!({}), json!({"target": "terminal"})] {
        let mut params = json!({"name": "codex"});
        params
            .as_object_mut()
            .unwrap()
            .extend(target.as_object().unwrap().clone());
        let _ = fs::remove_file(&env);
        let reply = ok(&sb, &service, params);
        assert_eq!(
            reply,
            json!({"opened": true, "target": "terminal", "command": format!("CODEX_HOME={home}/.codex codex login")})
        );
        waits(&sb, "the launch script", || env.exists() && argv.exists());
        assert_eq!(fs::read_to_string(&env).unwrap(), format!("{home}/.codex"));
    }
    let words = fs::read_to_string(&seen).unwrap();
    let lines: Vec<&str> = words.lines().collect();
    assert_eq!(lines[..before.len()], *before, "{words}");
    let script = PathBuf::from(lines[before.len()]);
    assert!(
        script.starts_with(sb.pacer_home().join("terminal")),
        "{script:?}"
    );
    let mode = fs::metadata(&script).map(|m| m.permissions().mode() & 0o777);
    assert!(mode.as_ref().is_ok_and(|m| *m == 0o700), "{mode:?}");
    no_core_reach(&sb);
}

/// On a host with no terminal app the reply is the command text; the dropped Orca target and
/// the tmux target outside tmux answer the same.
#[test]
fn s5_without_a_terminal_the_reply_is_the_command_text() {
    let sb = sandbox();
    let service = sb.serve();
    let home = sb.home().display().to_string();
    let want = json!({"opened": false, "target": "none", "command": format!("CODEX_HOME={home}/.codex codex login")});
    for target in ["auto", "terminal", "tmux", "orca"] {
        assert_eq!(
            ok(&sb, &service, json!({"name": "codex", "target": target})),
            want,
            "{target}"
        );
    }
    let claude = ok(&sb, &service, json!({"name": "claude"}));
    assert_eq!(
        claude["command"],
        json!(format!("CLAUDE_CONFIG_DIR={home}/.claude claude"))
    );
    // Interactive, with no terminal: the pacer command is the text.
    let mut sb = sb;
    sb.set_env("PACER_BIN", "/opt/pacer/pacer");
    let service = sb.serve();
    let init = ok(&sb, &service, json!({"interactive": "init"}));
    assert_eq!(
        init,
        json!({"opened": false, "target": "none", "command": "/opt/pacer/pacer init"})
    );
    no_core_reach(&sb);
}

/// The refusals and input checks stay native and unchanged: `builtin` is not an accepted target
/// (only the app's own requests use it), a stray `interactive` beside a name is a plain sign-in.
#[test]
fn s6_refusals_and_input_checks() {
    let sb = sandbox();
    let service = sb.serve();
    let check = |params: Value, status: u16, code: &str| {
        let (got, body) = call(&sb, &service, params.clone());
        assert!(got >= 400, "{params} {body}");
        let _ = status;
        assert_eq!(body["error"]["code"], code, "{params} {body}");
    };
    check(json!({"name": "nobody"}), 400, "invalid_input");
    check(json!({"name": "ep"}), 403, "not_allowed");
    check(
        json!({"name": "codex", "target": "builtin"}),
        400,
        "invalid_input",
    );
    check(json!({"interactive": "nope"}), 400, "invalid_input");
    check(
        json!({"interactive": "init", "worktree": ""}),
        400,
        "invalid_input",
    );
    check(
        json!({"interactive": "account-add-orca"}),
        403,
        "not_allowed",
    );
    let stray = ok(
        &sb,
        &service,
        json!({"name": "codex", "interactive": "init"}),
    );
    assert!(stray["command"].as_str().unwrap().contains("codex login"));
    no_core_reach(&sb);
}

/// tmux target: a window opened in a private tmux server (temp socket) runs the launch script.
/// Skipped (UNVERIFIED) where tmux is not installed.
#[test]
fn s7_tmux_opens_a_window_in_a_private_server() {
    if std::process::Command::new("tmux")
        .arg("-V")
        .output()
        .is_err()
    {
        eprintln!("UNVERIFIED: tmux is not installed");
        return;
    }
    let mut sb = sandbox();
    // The sandbox stubs name `tmux`; the private server needs the real one.
    let real = String::from_utf8(
        std::process::Command::new("sh")
            .args(["-c", "command -v tmux"])
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap();
    let real = real.trim().to_owned();
    let socket = root(&sb).join("tmux.sock");
    put(
        &sb,
        "tmux",
        &format!(
            "exec '{real}' -S '{}' -f /dev/null \"$@\"\n",
            socket.display()
        ),
    );
    let (env, _) = login_stub(&sb, "");
    let started = std::process::Command::new(&real)
        .args([
            "-S",
            &socket.to_string_lossy(),
            "-f",
            "/dev/null",
            "new-session",
            "-d",
            "-s",
            "a8",
            "sleep 60",
        ])
        .env_remove("TMUX")
        .env(
            "PATH",
            format!("{}:/usr/bin:/bin", sb.stubs_dir().display()),
        )
        .env("HOME", sb.home())
        .status()
        .unwrap();
    assert!(started.success());
    let stop = Stop(real.clone(), socket.clone());
    sb.set_env("TMUX", &format!("{},1,0", socket.display()));
    let service = sb.serve();
    let home = sb.home().display().to_string();
    let reply = ok(&sb, &service, json!({"name": "codex", "target": "tmux"}));
    assert_eq!(
        reply,
        json!({"opened": true, "target": "tmux", "command": format!("CODEX_HOME={home}/.codex codex login")})
    );
    waits(&sb, "the tmux window to run the login", || env.exists());
    assert_eq!(fs::read_to_string(&env).unwrap(), format!("{home}/.codex"));
    drop(stop);
}

struct Stop(String, PathBuf);

impl Drop for Stop {
    fn drop(&mut self) {
        let _ = std::process::Command::new(&self.0)
            .args(["-S", &self.1.to_string_lossy(), "kill-server"])
            .env_remove("TMUX")
            .status();
    }
}
