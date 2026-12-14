#![cfg(feature = "test-seams")]
#![allow(clippy::unwrap_used)]
//! C5 session verbs run only sandbox agents and the existing native service.
use pacer_acceptance::{Opts, Sandbox};
use serde_json::{Value, json};
use std::{fs, time::Duration};

fn sandbox() -> Sandbox {
    let mut sb = Sandbox::new(Opts { strategy_yaml: Some("planner: codex\naccounts:\n  claude: {kind: claude}\n  codex: {kind: codex}\nrunners:\n  claude-code: {}\nrouting:\n  - default: [claude-code]\n".into()), ..Opts::core_off() });
    let tmp = sb.scratch("session-tmp");
    sb.set_env("TMPDIR", tmp.to_str().unwrap());
    fs::write(sb.home().join(".claude.json"), r#"{"oauthAccount":{}}"#).unwrap();
    for name in [
        "codex",
        "opencode",
        "grok",
        "cursor",
        "cursor-agent",
        "launchctl",
        "systemctl",
        "security",
        "ssh",
        "open",
        "osascript",
        "tmux",
    ] {
        sb.stub_script(name, "#!/bin/sh\nexit 97\n");
    }
    sb.stub_script("claude", "#!/bin/sh\ncase \"$1\" in\n --version) echo 'Claude Code 2.0.0'; exit 0;;\n --help) echo '--session-id --resume --add-dir --model --settings'; exit 0;;\nesac\nprintf 'c5-session-output\\n'\ncase \"$*\" in *--resume*) while [ ! -f \"$PACER_RUN_DIR/go\" ]; do /bin/sleep 0.05; done;; esac\nexit 0\n");
    sb
}

#[test]
fn start_replay_io_resume_and_end_use_the_native_session() {
    let mut sb = sandbox();
    let service = sb.serve();
    sb.set_env("PACER_PORT", &service.port.to_string());
    let _hosts = Hosts(sb.pacer_home().join("runs"));
    let out = sb.cli(&[
        "session",
        "start",
        "--checkout",
        sb.repo().to_str().unwrap(),
        "--json",
        "--",
        "hello",
    ]);
    assert_eq!(out.code, 0, "{out:?}");
    let created: Value = serde_json::from_str(&out.stdout).unwrap();
    let id = created["task_id"]
        .as_str()
        .or(created["id"].as_str())
        .unwrap();
    let mut dir = None;
    assert!(
        sb.wait_until(Duration::from_secs(15), || {
            let task = pacer_store::TaskStore::open(sb.pacer_home())
                .unwrap()
                .read(id)
                .unwrap()
                .unwrap();
            dir = task["run"]["dir"].as_str().map(std::path::PathBuf::from);
            task["state"] != "running" && dir.as_ref().is_some_and(|p| p.join("exit").exists())
        }),
        "created={created}, dir={dir:?}, task={:?}",
        pacer_store::TaskStore::open(sb.pacer_home())
            .unwrap()
            .read(id)
            .unwrap()
    );
    let replay = sb.cli(&["attach", id, "--read-only"]);
    assert_eq!(replay.code, 0, "{replay:?}");
    assert!(replay.stdout.contains("c5-session-output"), "{replay:?}");
    let io = sb.cli(&["session", "io", id, "--json", "--timeout", "5"]);
    assert_eq!(io.code, 0, "{io:?}");
    assert!(io.stdout.contains("\"type\":\"exit\""), "{io:?}");
    let takeover = sb.cli(&["takeover", id, "--no-attach"]);
    assert_eq!(takeover.code, 1, "{takeover:?}");
    assert!(
        takeover.stderr.contains("requires a running task"),
        "{takeover:?}"
    );
    let resumed = sb.cli(&["session", "resume", id, "--json"]);
    assert_eq!(resumed.code, 0, "{resumed:?}");
    assert!(sb.wait_until(Duration::from_secs(10), || {
        let task = pacer_store::TaskStore::open(sb.pacer_home())
            .unwrap()
            .read(id)
            .unwrap()
            .unwrap();
        task["run"]["dir"]
            .as_str()
            .is_some_and(|dir| std::path::Path::new(dir).join("pid").exists())
    }));
    let ended = sb.cli(&["session", "end", id]);
    assert_eq!(ended.code, 0, "{ended:?}");
    assert!(ended.stdout.contains("ended."));
}

#[test]
fn attachment_roundtrip_and_exclusive_download() {
    let mut sb = sandbox();
    let service = sb.serve();
    sb.set_env("PACER_PORT", &service.port.to_string());
    let draft = sb.http(&service, "session.draft.create", json!({})).json()["result"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let input = sb.scratch("files").join("input.txt");
    fs::write(&input, b"attachment evidence\n").unwrap();
    let uploaded = sb.cli(&[
        "attachment",
        "upload",
        "--draft",
        &draft,
        "--file",
        input.to_str().unwrap(),
        "--json",
    ]);
    assert_eq!(uploaded.code, 0, "{uploaded:?}");
    let value: Value = serde_json::from_str(&uploaded.stdout).unwrap();
    let id = value["result"]["id"].as_str().unwrap();
    let listed = sb.cli(&["attachment", "list", "--draft", &draft, "--json"]);
    assert_eq!(listed.code, 0, "{listed:?}");
    assert!(listed.stdout.contains(id));
    let output = sb.scratch("files").join("download.txt");
    let args = [
        "attachment",
        "download",
        "--draft",
        &draft,
        "--id",
        id,
        "--out",
        output.to_str().unwrap(),
        "--json",
    ];
    let downloaded = sb.cli(&args);
    assert_eq!(downloaded.code, 0, "{downloaded:?}");
    assert_eq!(fs::read(&output).unwrap(), b"attachment evidence\n");
    assert_eq!(sb.cli(&args).code, 2);
    let removed = sb.cli(&[
        "attachment",
        "remove",
        "--draft",
        &draft,
        "--id",
        id,
        "--json",
    ]);
    assert_eq!(removed.code, 0, "{removed:?}");
}

#[test]
fn session_validation_stays_in_rust_and_returns_ts_exit_codes() {
    let sb = sandbox();
    for args in [
        vec!["session", "start", "hello"],
        vec!["session", "start", "--"],
        vec!["session", "end"],
        vec!["session", "io", "bad/id"],
        vec!["session", "io", "task", "--force"],
        vec!["session", "io", "task", "--timeout", "0"],
    ] {
        let out = sb.cli(&args);
        assert_eq!(out.code, 2, "{args:?}: {out:?}");
        assert!(!out.stderr.contains("not yet available"), "{out:?}");
    }
}

struct Hosts(std::path::PathBuf);
impl Drop for Hosts {
    fn drop(&mut self) {
        fn visit(path: &std::path::Path) {
            if path.join("host.stop.token").is_file() {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .unwrap();
                let _ = runtime.block_on(pacer_session_host::run_dir::stop_run(path, 1000));
                return;
            }
            for entry in fs::read_dir(path).into_iter().flatten().flatten() {
                if entry.file_type().is_ok_and(|t| t.is_dir()) {
                    visit(&entry.path());
                }
            }
        }
        visit(&self.0);
    }
}

#[test]
fn json_session_input_survives_output_between_line_fragments() {
    let mut sb = sandbox();
    sb.stub_script("claude","#!/bin/sh\ncase \"$1\" in --version) echo 'Claude Code 2.0.0';exit 0;; --help) echo '--session-id --resume --add-dir --model --settings';exit 0;; esac\nwhile :; do printf 'c5-live-output\\n'; /bin/sleep 0.05; done\n");
    let service = sb.serve();
    sb.set_env("PACER_PORT", &service.port.to_string());
    let _hosts = Hosts(sb.pacer_home().join("runs"));
    let created = sb.cli(&[
        "session",
        "start",
        "--checkout",
        sb.repo().to_str().unwrap(),
        "--json",
        "--",
        "hello",
    ]);
    assert_eq!(created.code, 0, "{created:?}");
    let value: Value = serde_json::from_str(&created.stdout).unwrap();
    let id = value["task_id"].as_str().or(value["id"].as_str()).unwrap();
    let mut io = sb.session_io(id);
    io.write_bytes(br#"{"type":"de"#);
    assert!(sb.wait_until(Duration::from_secs(3), || {
        io.read(Duration::from_millis(100))
            .is_some_and(|v| v["type"] == "output")
    }));
    io.write_bytes(b"tach\"}\n");
    assert_eq!(io.finish(), Some(0));
}
