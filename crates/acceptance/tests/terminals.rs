#![allow(clippy::unwrap_used)]
//! S5.5 scenarios 1-7: terminals, the session viewer and the attach client, with the core off.
//!
//! Every terminal shell is a stub script named by `PACER_TEST_TERMINAL_SHELL` (a `test-seams`
//! override), so no account login shell ever runs. Long socket paths go under a private `TMPDIR`
//! inside the sandbox, never the shared `$TMPDIR/pacer-<uid>`. No terminal app is opened: the
//! configured `terminal.open` template names a recording stub first on `PATH`.
use pacer_acceptance::{Opts, Sandbox};
use pacer_store::TaskStore;
use serde_json::{Value, json};
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
};

const TASK: &str = "t-20261211-090000-aaaa";

fn now() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs_f64()
}

fn root(sb: &Sandbox) -> PathBuf {
    sb.home().parent().unwrap().to_path_buf()
}

fn script(path: &Path, body: &str) {
    fs::write(path, format!("#!/bin/sh\n{body}")).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

/// A core-off sandbox whose temp directory is private to it.
fn sandbox() -> Sandbox {
    let mut sb = Sandbox::new(Opts::core_off());
    let tmp = root(&sb).join("t");
    fs::create_dir_all(&tmp).unwrap();
    sb.set_env("TMPDIR", &tmp.to_string_lossy());
    sb.set_env("PACER_LOGIN_ENV", "off");
    sb
}

fn result(reply: &pacer_acceptance::HttpReply) -> Value {
    let body = reply.json();
    assert!(body.get("error").is_none(), "{body}");
    body["result"].clone()
}

#[cfg(feature = "test-seams")]
mod shells {
    use super::*;
    use pacer_acceptance::{Service, SseReader};
    use std::time::Duration;
    use std::{
        io::{Read, Write},
        os::unix::net::UnixStream,
    };

    fn list(sb: &Sandbox, service: &Service) -> Vec<Value> {
        result(&sb.http(service, "terminal.list", json!({})))
            .as_array()
            .cloned()
            .unwrap_or_default()
    }

    fn pid_alive(pid: i32) -> bool {
        use nix::{errno::Errno, sys::signal::kill, unistd::Pid};
        matches!(kill(Pid::from_raw(pid), None), Ok(()) | Err(Errno::EPERM))
    }

    fn ps(pid: i32, field: &str) -> String {
        std::process::Command::new("/bin/ps")
            .args(["-ww", "-p", &pid.to_string(), "-o", &format!("{field}=")])
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
            .unwrap_or_default()
    }

    /// Stops a terminal's session host and its shell on every path, a failed assertion
    /// included. It signals only the recorded pids, after checking they are still the host
    /// (`pacer _session`) and the host's own child.
    pub struct HostGuard(pub PathBuf);

    impl Drop for HostGuard {
        fn drop(&mut self) {
            use nix::{
                sys::signal::{Signal, kill},
                unistd::Pid,
            };
            let read = |name: &str| {
                fs::read_to_string(self.0.join(name))
                    .ok()
                    .and_then(|text| text.trim().parse::<i32>().ok())
            };
            let Some(host) = read("pid") else {
                return;
            };
            let own = format!("_session {}", self.0.display());
            if !pid_alive(host) || !ps(host, "command").contains(&own) {
                return;
            }
            if let Some(child) = read("child")
                && ps(child, "ppid") == host.to_string()
            {
                let _ = kill(Pid::from_raw(child), Signal::SIGKILL);
            }
            let _ = kill(Pid::from_raw(host), Signal::SIGTERM);
            let end = std::time::Instant::now() + Duration::from_secs(3);
            while pid_alive(host) && std::time::Instant::now() < end {
                std::thread::sleep(Duration::from_millis(50));
            }
            if pid_alive(host) {
                let _ = kill(Pid::from_raw(host), Signal::SIGKILL);
            }
        }
    }

    /// Installs a stub shell and points the service at it.
    pub fn shell(sb: &mut Sandbox, body: &str) -> PathBuf {
        let path = root(sb).join("stub-shell");
        script(&path, body);
        sb.set_env("PACER_TEST_TERMINAL_SHELL", &path.to_string_lossy());
        path
    }

    pub fn create(sb: &Sandbox, service: &Service, request: &str) -> Value {
        result(&sb.http(
            service,
            "terminal.create",
            json!({"request_id": request, "kind": "shell"}),
        ))
    }

    pub fn close(sb: &Sandbox, service: &Service, id: &str) {
        let rev = list(sb, service)
            .into_iter()
            .find(|t| t["id"] == id)
            .map(|t| t["rev"].clone());
        if let Some(rev) = rev {
            sb.http(
                service,
                "terminal.close",
                json!({"id": id, "expect_rev": rev}),
            );
        }
    }

    pub fn terminal_dir(sb: &Sandbox, id: &str) -> PathBuf {
        sb.pacer_home().join("terminals").join(id)
    }

    pub fn socket(dir: &Path) -> PathBuf {
        match fs::read_to_string(dir.join("session.sock.path")) {
            Ok(path) => PathBuf::from(path.trim()),
            Err(_) => dir.join("session.sock"),
        }
    }

    fn wire(kind: u8, data: &[u8]) -> Vec<u8> {
        let mut out = vec![kind];
        out.extend_from_slice(&u32::try_from(data.len()).unwrap().to_be_bytes());
        out.extend_from_slice(data);
        out
    }

    /// One viewer on the session socket, speaking the framed protocol by hand.
    pub struct Viewer {
        stream: UnixStream,
        pending: Vec<u8>,
        pub frames: Vec<(u8, Vec<u8>)>,
    }

    impl Viewer {
        pub fn join(dir: &Path, label: &str, read_only: bool) -> Self {
            let stream = UnixStream::connect(socket(dir)).unwrap();
            let mut hello = json!({"v": 1, "versions": [2, 2], "client": "cli", "label": label, "cols": 80, "rows": 24});
            if read_only {
                hello["readOnly"] = json!(true);
            }
            let mut viewer = Self {
                stream,
                pending: Vec::new(),
                frames: Vec::new(),
            };
            viewer.send(1, hello.to_string().as_bytes());
            viewer
        }
        pub fn send(&mut self, kind: u8, data: &[u8]) {
            self.stream.write_all(&wire(kind, data)).unwrap();
        }
        /// Reads frames until `until` holds or `timeout` passes. Panics on a malformed frame.
        pub fn read_until(&mut self, timeout: Duration, until: impl Fn(&Self) -> bool) -> bool {
            let end = std::time::Instant::now() + timeout;
            self.stream
                .set_read_timeout(Some(Duration::from_millis(200)))
                .unwrap();
            while std::time::Instant::now() < end {
                if until(self) {
                    return true;
                }
                let mut buf = [0u8; 8192];
                match self.stream.read(&mut buf) {
                    Ok(0) => return until(self),
                    Ok(n) => self.pending.extend_from_slice(&buf[..n]),
                    Err(_) => continue,
                }
                while self.pending.len() >= 5 {
                    let len = u32::from_be_bytes(self.pending[1..5].try_into().unwrap()) as usize;
                    assert!(len <= 16 * 1024 * 1024, "corrupt frame length {len}");
                    if self.pending.len() < 5 + len {
                        break;
                    }
                    let frame: Vec<u8> = self.pending.drain(..5 + len).collect();
                    assert!(
                        (1..=15).contains(&frame[0]),
                        "unknown frame type {}",
                        frame[0]
                    );
                    self.frames.push((frame[0], frame[5..].to_vec()));
                }
            }
            until(self)
        }
        pub fn output(&self) -> String {
            self.frames
                .iter()
                .filter(|(kind, _)| *kind == 2 || *kind == 3)
                .map(|(_, data)| String::from_utf8_lossy(data).into_owned())
                .collect()
        }
    }

    fn data(event: &pacer_acceptance::SseEvent) -> Value {
        serde_json::from_str(&event.data).unwrap_or(Value::Null)
    }

    fn terminal_event(
        stream: &mut SseReader,
        id: &str,
        timeout: Duration,
        seen: &mut Vec<String>,
    ) -> Option<Value> {
        let end = std::time::Instant::now() + timeout;
        while std::time::Instant::now() < end {
            let Some(event) = stream.next_event(Duration::from_millis(500)) else {
                continue;
            };
            seen.push(format!("{} {}", event.event, event.data));
            let body = data(&event);
            // `/v3/events` names an entity event after its kind and sends the record as data.
            if event.event == "terminal"
                && body["id"] == id
                && body["live"] == false
                && body["exit"] == 3
            {
                return Some(body);
            }
        }
        None
    }

    /// Scenario 1: the shell exits; `terminal.list` shows it ended within 10 s and the liveness
    /// loop publishes the change on `/v3/events` without any client polling.
    #[test]
    fn s1_a_shell_exit_is_listed_and_published_within_ten_seconds() {
        let mut sb = sandbox();
        let go = root(&sb).join("go");
        shell(
            &mut sb,
            &format!(
                "printf 'READY\\n'\nwhile [ ! -f '{}' ]; do sleep 0.1; done\nexit 3\n",
                go.display()
            ),
        );
        let service = sb.serve();
        let created = create(&sb, &service, "s1");
        let id = created["id"].as_str().unwrap().to_owned();
        let _host = HostGuard(terminal_dir(&sb, &id));
        assert_eq!(created["live"], true, "{created}");
        // A new host is a current 1.2 host from the first reply on (never "an older pacer").
        assert_eq!(created["hostVersion"]["supported"], true, "{created}");
        let mut stream = sb.events(&service, Some("0"));
        fs::write(&go, "").unwrap();
        let start = std::time::Instant::now();
        let mut seen = Vec::new();
        let event = terminal_event(&mut stream, &id, Duration::from_secs(10), &mut seen)
            .unwrap_or_else(|| {
                panic!(
                    "no terminal liveness event within 10 s: {seen:?} {:?}",
                    list(&sb, &service)
                )
            });
        assert!(start.elapsed() < Duration::from_secs(10));
        assert_eq!(event["exit"], 3);
        let created_event = seen
            .iter()
            .filter_map(|line| line.strip_prefix("terminal "))
            .filter_map(|body| serde_json::from_str::<Value>(body).ok())
            .find(|body| body["id"] == id.as_str() && body["live"] == true)
            .unwrap_or_else(|| panic!("no create event: {seen:?}"));
        assert_eq!(
            created_event["hostVersion"]["supported"], true,
            "{created_event}"
        );
        let listed = list(&sb, &service);
        let row = listed.iter().find(|t| t["id"] == id.as_str()).unwrap();
        assert_eq!(
            (row["live"].clone(), row["exit"].clone()),
            (json!(false), json!(3))
        );
        let health = sb.http_raw(&service, "GET", "/health").json();
        assert!(
            health["runtime"]["loops"]["terminal-liveness"]["ticks"]
                .as_u64()
                .unwrap_or(0)
                > 0,
            "{health}"
        );
        // The published marker is the durable baseline a restarted service compares with; it
        // advances once the event reached the outbox.
        let marker = terminal_dir(&sb, &id).join("published.json");
        let read = || {
            serde_json::from_slice::<Value>(&fs::read(&marker).unwrap_or_default())
                .unwrap_or(Value::Null)
        };
        let expected = json!({"live": false, "exit": 3, "rev": 1});
        assert!(
            sb.wait_until(Duration::from_secs(5), || read() == expected),
            "marker {}",
            read()
        );
        close(&sb, &service, &id);
    }

    /// Scenario 2: output carrying a `secrets/*.key` value is masked in the recording, and
    /// `pacer attach <id> --replay` shows the mask.
    #[test]
    fn s2_replay_masks_a_secret_from_the_key_store() {
        let mut sb = sandbox();
        let secret = "s5-5-very-secret-value-42";
        fs::create_dir_all(sb.pacer_home().join("secrets")).unwrap();
        fs::write(sb.pacer_home().join("secrets/demo.key"), secret).unwrap();
        let plain = root(&sb).join("plain.txt");
        fs::write(&plain, format!("token={secret}\n")).unwrap();
        shell(
            &mut sb,
            &format!(
                "printf 'begin\\n'\n/bin/cat '{}'\nprintf 'end\\n'\nexit 3\n",
                plain.display()
            ),
        );
        let service = sb.serve();
        let id = create(&sb, &service, "s2")["id"]
            .as_str()
            .unwrap()
            .to_owned();
        let _host = HostGuard(terminal_dir(&sb, &id));
        let dir = terminal_dir(&sb, &id);
        assert!(
            sb.wait_until(Duration::from_secs(15), || dir.join("exit").exists()),
            "the stub shell never exited"
        );
        let out = sb.cli(&["attach", &id, "--replay"]);
        assert_eq!(out.code, 0, "{out:?}");
        assert!(out.stdout.contains("token=****"), "{out:?}");
        assert!(out.stdout.contains("end"), "{out:?}");
        assert!(!out.stdout.contains(secret), "{out:?}");
        for name in ["session.log", "session.ckpt", "session.log.1"] {
            if let Ok(bytes) = fs::read(dir.join(name)) {
                let text = String::from_utf8_lossy(&bytes);
                assert!(!text.contains(secret), "{name} holds the secret");
            }
        }
        assert!(!sb.marker_present());
        close(&sb, &service, &id);
    }

    /// Scenario 3: a run directory whose socket path is over 103 bytes gets a short socket under
    /// `<TMPDIR>/pacer-<uid>/` (mode 0700), and a viewer still attaches through it.
    #[test]
    fn s3_a_long_socket_path_moves_to_a_private_short_directory() {
        let mut sb = sandbox();
        // A PACER_HOME spelled through a long symlink makes every run directory long.
        let long = root(&sb).join("l".repeat(70));
        fs::create_dir_all(&long).unwrap();
        let home = long.join("ph");
        std::os::unix::fs::symlink(sb.pacer_home(), &home).unwrap();
        sb.set_env("PACER_HOME", &home.to_string_lossy());
        shell(&mut sb, "printf 'READY\\n'\nexec /bin/cat\n");
        let service = sb.serve();
        let id = create(&sb, &service, "s3")["id"]
            .as_str()
            .unwrap()
            .to_owned();
        let _host = HostGuard(home.join("terminals").join(&id));
        let dir = home.join("terminals").join(&id);
        assert!(dir.join("session.sock").as_os_str().len() >= 104);
        assert!(
            sb.wait_until(Duration::from_secs(15), || dir
                .join("session.sock.path")
                .exists()),
            "no short socket alias"
        );
        let short = socket(&dir);
        let uid = std::os::unix::fs::MetadataExt::uid(&fs::metadata(sb.pacer_home()).unwrap());
        let base = root(&sb).join("t").join(format!("pacer-{uid}"));
        assert_eq!(short.parent(), Some(base.as_path()));
        assert!(short.as_os_str().len() < 104);
        assert_eq!(
            fs::metadata(&base).unwrap().permissions().mode() & 0o777,
            0o700
        );
        let mut viewer = Viewer::join(&dir, "long", false);
        assert!(viewer.read_until(Duration::from_secs(10), |v| v.output().contains("READY")));
        close(&sb, &service, &id);
        assert!(
            sb.wait_until(Duration::from_secs(10), || !short.exists()),
            "the short socket outlived its session"
        );
    }

    /// Scenario 4: the service dies with a terminal open; the session host keeps running, and
    /// the restarted service lists the terminal as live. The test kills the host by its pid.
    #[test]
    fn s4_the_session_host_outlives_the_service() {
        let mut sb = sandbox();
        let go = root(&sb).join("go");
        shell(
            &mut sb,
            &format!(
                "printf 'READY\\n'\nwhile [ ! -f '{}' ]; do sleep 0.1; done\nexit 0\n",
                go.display()
            ),
        );
        let service = sb.serve();
        let id = create(&sb, &service, "s4")["id"]
            .as_str()
            .unwrap()
            .to_owned();
        let dir = terminal_dir(&sb, &id);
        let host: i32 = fs::read_to_string(dir.join("pid"))
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        assert!(pid_alive(host));
        drop(service); // SIGKILL to the service's whole process group.
        std::thread::sleep(Duration::from_millis(300));
        let survived = pid_alive(host);
        let restarted = sb.serve();
        let listed = list(&sb, &restarted);
        let row = listed.iter().find(|t| t["id"] == id.as_str()).cloned();
        // Clean up before asserting: the host is ours, signalled by its recorded pid only.
        let own = format!("_session {}", dir.display());
        if pid_alive(host) && ps(host, "command").contains(&own) {
            use nix::{
                sys::signal::{Signal, kill},
                unistd::Pid,
            };
            let _ = kill(Pid::from_raw(host), Signal::SIGTERM);
            if !sb.wait_until(Duration::from_secs(5), || !pid_alive(host)) {
                let _ = kill(Pid::from_raw(host), Signal::SIGKILL);
            }
        }
        fs::write(&go, "").unwrap();
        assert!(survived, "the session host died with the service");
        let row = row.unwrap_or_else(|| panic!("terminal missing after restart: {listed:?}"));
        assert_eq!(row["live"], true, "{row}");
        assert!(
            sb.wait_until(Duration::from_secs(10), || !pid_alive(host)),
            "the session host is still running"
        );
    }

    /// Scenario 5: two typing viewers and one read-only viewer share the PTY (session 1.2): both
    /// writers' input arrives, the read-only viewer's never does, and every frame decodes.
    #[test]
    fn s5_two_viewers_type_into_one_shared_pty() {
        let mut sb = sandbox();
        shell(&mut sb, "printf 'READY\\n'\nexec /bin/cat\n");
        let service = sb.serve();
        let id = create(&sb, &service, "s5")["id"]
            .as_str()
            .unwrap()
            .to_owned();
        let host_guard = HostGuard(terminal_dir(&sb, &id));
        let dir = terminal_dir(&sb, &id);
        assert!(sb.wait_until(Duration::from_secs(15), || socket(&dir).exists()));
        let mut a = Viewer::join(&dir, "alpha-view", false);
        let mut b = Viewer::join(&dir, "bravo-view", false);
        let mut c = Viewer::join(&dir, "watcher", true);
        for viewer in [&mut a, &mut b, &mut c] {
            assert!(viewer.read_until(Duration::from_secs(10), |v| v.output().contains("READY")));
        }
        a.send(10, b"alpha-line\n");
        b.send(10, b"bravo-line\n");
        c.send(10, b"charlie-line\n");
        a.send(10, b"after-both\n");
        assert!(
            a.read_until(Duration::from_secs(10), |v| {
                let out = v.output();
                out.matches("alpha-line").count() >= 2
                    && out.matches("bravo-line").count() >= 2
                    && out.matches("after-both").count() >= 2
            }),
            "viewer A saw {:?}",
            a.output()
        );
        assert!(c.read_until(
            Duration::from_secs(5),
            |v| v.output().matches("after-both").count() >= 2
        ));
        for viewer in [&a, &c] {
            assert!(
                !viewer.output().contains("charlie-line"),
                "{:?}",
                viewer.output()
            );
        }
        let control: Vec<Value> = a
            .frames
            .iter()
            .filter(|(kind, _)| *kind == 5)
            .map(|(_, data)| serde_json::from_slice(data).unwrap())
            .collect();
        assert!(
            control.iter().all(|state| state["controller"].is_null()),
            "{control:?}"
        );
        assert_eq!(control[0]["versions"], json!([2, 2]));
        // The guard alone stops the host and its shell (the path a failed assertion takes).
        let read = |name: &str| -> i32 {
            fs::read_to_string(dir.join(name))
                .unwrap()
                .trim()
                .parse()
                .unwrap()
        };
        let (host, child) = (read("pid"), read("child"));
        assert!(pid_alive(host) && pid_alive(child));
        drop(host_guard);
        assert!(
            sb.wait_until(Duration::from_secs(5), || !pid_alive(host)
                && !pid_alive(child)),
            "the guard left the host or its shell running"
        );
    }
}

/// A task with a recorded PTY session, for the viewer-opening scenarios.
fn session_task(sb: &Sandbox) {
    let run = root(sb).join("run");
    fs::create_dir_all(&run).unwrap();
    fs::write(run.join("session.log"), b"").unwrap();
    let task = json!({"id": TASK, "rev": 1, "state": "running", "createdAt": now(),
        "title": "Viewer", "brief": {"repo": sb.repo(), "goal": "watch"}, "attempts": [],
        "executor": "codex", "run": {"attempt": 1, "dir": run}});
    TaskStore::open(sb.pacer_home())
        .unwrap()
        .insert(&task, now())
        .unwrap();
}

/// A recording stub first on `PATH`, named by a `terminal.open` template with shell syntax.
fn recorder(sb: &Sandbox) -> PathBuf {
    let seen = root(sb).join("recorder.argv");
    let stubs = root(sb).join("stubs");
    script(
        &stubs.join("recorder"),
        &format!(
            "printf '%s\\n' \"$@\" > '{}'\n/usr/bin/env > '{}'\n",
            seen.display(),
            root(sb).join("recorder.env").display()
        ),
    );
    for name in ["open", "osascript", "tmux"] {
        script(&stubs.join(name), "exit 97\n");
    }
    fs::write(
        sb.pacer_home().join("strategy.yaml"),
        "planner: claude-code\naccounts:\n  claude: {kind: claude}\nterminal:\n  open: \"recorder --x;touch$(pwned) `id` {cmd}\"\n",
    )
    .unwrap();
    seen
}

/// Scenario 6: on a headless host (an SSH session, no display) `task.attach` with target
/// `terminal` opens nothing and returns the copyable `pacer attach <id>`. The headless
/// environment exists only in the service child.
#[test]
fn s6_a_headless_host_returns_the_attach_command() {
    let mut sb = sandbox();
    sb.set_env("SSH_CONNECTION", "192.0.2.1 50000 192.0.2.2 22");
    sb.set_env("SSH_TTY", "/dev/ttys999");
    let seen = recorder(&sb);
    session_task(&sb);
    let service = sb.serve();
    let session = result(&sb.http(&service, "task.session", json!({"id": TASK})));
    assert_eq!(session["targets"], json!(["here"]), "{session}");
    let reply = result(&sb.http(
        &service,
        "task.attach",
        json!({"id": TASK, "target": "terminal"}),
    ));
    assert_eq!(
        reply,
        json!({"opened": false, "command": format!("pacer attach {TASK}")})
    );
    sb.set_env("PACER_PORT", &service.port.to_string());
    let out = sb.cli(&["attach", TASK, "--open"]);
    assert_eq!(
        (out.code, out.stdout.trim()),
        (0, format!("pacer attach {TASK}").as_str()),
        "{out:?}"
    );
    assert!(!seen.exists(), "a terminal was opened on a headless host");
    // The dropped Orca target answers with the command too.
    let orca = result(&sb.http(
        &service,
        "task.attach",
        json!({"id": TASK, "target": "orca"}),
    ));
    assert_eq!(orca["opened"], false);
}

/// Scenario 7: a `terminal.open` template with `;`, `$(...)` and backticks is split into argv
/// words: the recorder receives them literally and no shell runs them.
#[test]
fn s7_a_template_with_shell_syntax_runs_no_shell() {
    let mut sb = sandbox();
    // A desktop: macOS always, Linux through a display name.
    sb.set_env("DISPLAY", ":99");
    // A key in the service environment never reaches the launched terminal app (SEC-2).
    sb.set_env("PACER_KEY_S55", "s55-key-value");
    let seen = recorder(&sb);
    session_task(&sb);
    let service = sb.serve();
    let session = result(&sb.http(&service, "task.session", json!({"id": TASK})));
    assert!(
        session["targets"]
            .as_array()
            .unwrap()
            .contains(&json!("terminal")),
        "{session}"
    );
    let reply = result(&sb.http(
        &service,
        "task.attach",
        json!({"id": TASK, "target": "terminal"}),
    ));
    assert_eq!(reply, json!({"opened": true}));
    let argv: Vec<String> = fs::read_to_string(&seen)
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect();
    assert_eq!(argv, ["--x;touch$(pwned)", "`id`", "pacer", "attach", TASK]);
    let launched = fs::read_to_string(root(&sb).join("recorder.env")).unwrap();
    assert!(launched.contains("PATH="), "{launched}");
    assert!(!launched.contains("PACER_KEY_S55"), "{launched}");
    assert!(!launched.contains("s55-key-value"), "{launched}");
    assert!(!sb.repo().join("pwned").exists());
    assert!(!sb.home().join("pwned").exists());
    assert!(!sb.marker_present());
}
