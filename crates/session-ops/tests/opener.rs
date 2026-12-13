//! Native terminal opener contracts from B5-6.
#![allow(clippy::unwrap_used, clippy::type_complexity)]

use pacer_config::host::shell_quote;
use pacer_foundation::Ctx;
use pacer_foundation::api::Code;
use pacer_session_ops::opener::{
    NativeTerminalOpener, OpenTarget, TerminalDeps, TerminalOpener, TerminalRequest,
    launch_script_contents, open_in_terminal,
};
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

fn ctx(dir: &tempfile::TempDir) -> Ctx {
    let pacer_home = dir.path().join(".pacer");
    std::fs::create_dir_all(&pacer_home).unwrap();
    Ctx::with(
        dir.path().into(),
        pacer_home,
        HashMap::new(),
        1_800_000_000.0,
    )
}

fn headless_deps() -> TerminalDeps {
    let noop_run = Arc::new(
        |_argv: Vec<String>, _timeout: u64, _env: BTreeMap<String, String>| {
            Box::pin(async {
                pacer_session_ops::opener::RunOutcome {
                    code: 1,
                    stdout: String::new(),
                }
            })
                as std::pin::Pin<
                    Box<
                        dyn std::future::Future<Output = pacer_session_ops::opener::RunOutcome>
                            + Send,
                    >,
                >
        },
    );
    TerminalDeps::for_test("linux", BTreeMap::new(), Arc::new(|_| None), noop_run)
}

#[tokio::test]
async fn empty_argv_is_invalid() {
    let dir = tempfile::tempdir().unwrap();
    let request = TerminalRequest {
        argv: vec![],
        env: BTreeMap::new(),
        title: "t".into(),
        target: OpenTarget::Auto,
        worktree: None,
        request_id: None,
    };
    let out = NativeTerminalOpener.open(&ctx(&dir), request).await;
    assert!(out.is_err());
    let err = out.unwrap_err();
    assert_eq!(err.code, Code::InvalidInput);
    assert_eq!(err.message, "terminal command is empty");
}

#[tokio::test]
async fn invalid_env_name_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let mut env = BTreeMap::new();
    env.insert("1BAD".into(), "x".into());
    let request = TerminalRequest {
        argv: vec!["echo".into(), "hi".into()],
        env,
        title: "t".into(),
        target: OpenTarget::Auto,
        worktree: None,
        request_id: None,
    };
    let out = open_in_terminal(&ctx(&dir), request, &headless_deps()).await;
    assert!(out.is_err());
    let err = out.unwrap_err();
    assert_eq!(err.code, Code::InvalidInput);
    assert_eq!(err.message, "invalid environment variable name");
}

#[tokio::test]
async fn headless_auto_reports_none() {
    let dir = tempfile::tempdir().unwrap();
    let request = TerminalRequest {
        argv: vec!["echo".into(), "hi".into()],
        env: BTreeMap::new(),
        title: "t".into(),
        target: OpenTarget::Auto,
        worktree: None,
        request_id: None,
    };
    let opened = open_in_terminal(&ctx(&dir), request, &headless_deps())
        .await
        .unwrap();
    assert!(!opened.opened);
    assert_eq!(opened.target, "none");
    assert_eq!(opened.command, "echo hi");
    assert!(opened.terminal_id.is_none());
}

#[tokio::test]
async fn builtin_refuses_a_launcher_that_never_persists_child_identity() {
    let dir = tempfile::tempdir().unwrap();
    let request = TerminalRequest {
        argv: vec!["echo".into(), "hello".into()],
        env: BTreeMap::new(),
        title: "Action".into(),
        target: OpenTarget::Builtin,
        worktree: Some(PathBuf::from("/tmp")),
        request_id: Some("req-1".into()),
    };
    // current_exe is this libtest binary, not the `_session` front door.
    // Previously this falsely reported success after libtest exited. Successful
    // built-in launches are exercised through the real binary in acceptance.
    let error = NativeTerminalOpener
        .open(&ctx(&dir), request)
        .await
        .unwrap_err();
    assert_eq!(error.code, Code::NotAllowed);
    assert_eq!(error.message, "Could not start terminal");
    assert_eq!(
        error.hint.as_deref(),
        Some("host exited before persisting child identity")
    );
}

#[test]
fn launch_script_golden_matches_typescript_template() {
    let command = "CODEX_HOME='/tmp/a b' codex login";
    let receipt = "/tmp/.pacer/desktop-updates/terminal-lease-id";
    let lease = "11111111-2222-4333-8444-555555555555";
    let script = launch_script_contents(command, receipt, lease);
    let expected = format!(
        "#!/bin/sh\n\
         umask 077\n\
         unset PACER_ADMISSION_LEASE PACER_ADMISSION_TASK PACER_ADMISSION_SESSION PACER_ADMISSION_DIR PACER_COMPLETION_NONCE\n\
         unset pacer_receipt_dir pacer_receipt_nonce\n\
         pacer_receipt_dir={}\n\
         pacer_receipt_nonce={}\n\
         if ! /bin/mkdir \"$pacer_receipt_dir/claimed\"; then exit 125; fi\n\
         {command}\n\
         pacer_exit=$?\n\
         printf '%s\\n' \"$pacer_exit\" > \"$pacer_receipt_dir/exit.tmp\" && /bin/mv \"$pacer_receipt_dir/exit.tmp\" \"$pacer_receipt_dir/exit\"\n\
         printf '%s\\n' \"$pacer_receipt_nonce\" > \"$pacer_receipt_dir/admission.complete.tmp\" && /bin/mv \"$pacer_receipt_dir/admission.complete.tmp\" \"$pacer_receipt_dir/admission.complete\"\n\
         exit \"$pacer_exit\"\n",
        shell_quote(receipt),
        shell_quote(lease),
    );
    assert_eq!(script, expected);
}

#[tokio::test]
async fn darwin_open_writes_launch_script_without_gui() {
    let dir = tempfile::tempdir().unwrap();
    let scripts: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let scripts_run = scripts.clone();
    let run: Arc<
        dyn Fn(
                Vec<String>,
                u64,
                BTreeMap<String, String>,
            ) -> std::pin::Pin<
                Box<
                    dyn std::future::Future<Output = pacer_session_ops::opener::RunOutcome>
                        + Send
                        + 'static,
                >,
            > + Send
            + Sync,
    > = Arc::new(move |argv, _timeout, _env| {
        let scripts = scripts_run.clone();
        Box::pin(async move {
            if argv.first().map(String::as_str) == Some("open") {
                if let Some(path) = argv.get(3) {
                    scripts.lock().unwrap().push(path.clone());
                }
                return pacer_session_ops::opener::RunOutcome {
                    code: 0,
                    stdout: String::new(),
                };
            }
            pacer_session_ops::opener::RunOutcome {
                code: 1,
                stdout: String::new(),
            }
        })
    });
    let deps = TerminalDeps::for_test(
        "darwin",
        BTreeMap::from([("TERM_PROGRAM".into(), "Apple_Terminal".into())]),
        Arc::new(|name| (name == "open").then(|| "/usr/bin/open".into())),
        run,
    );
    let request = TerminalRequest {
        argv: vec!["codex".into(), "login".into()],
        env: BTreeMap::from([("CODEX_HOME".into(), "/tmp/a b".into())]),
        title: "Sign in".into(),
        target: OpenTarget::Terminal,
        worktree: None,
        request_id: None,
    };
    let opened = open_in_terminal(&ctx(&dir), request, &deps).await.unwrap();
    assert!(opened.opened);
    assert_eq!(opened.target, "terminal");
    let path = scripts.lock().unwrap().pop().unwrap();
    let bytes = std::fs::read(&path).unwrap();
    let body = String::from_utf8(bytes).unwrap();
    assert!(body.contains("CODEX_HOME='/tmp/a b' codex login"));
    assert!(body.contains("unset PACER_ADMISSION_LEASE"));
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(
        std::fs::metadata(path).unwrap().permissions().mode() & 0o777,
        0o700
    );
}

type Recorded = Arc<Mutex<Vec<Vec<String>>>>;

fn recording_deps(
    platform: &'static str,
    env: BTreeMap<String, String>,
) -> (TerminalDeps, Recorded) {
    let seen: Recorded = Arc::new(Mutex::new(Vec::new()));
    let record = seen.clone();
    let run: Arc<
        dyn Fn(
                Vec<String>,
                u64,
                BTreeMap<String, String>,
            ) -> std::pin::Pin<
                Box<
                    dyn std::future::Future<Output = pacer_session_ops::opener::RunOutcome>
                        + Send
                        + 'static,
                >,
            > + Send
            + Sync,
    > = Arc::new(move |argv, _timeout, _env| {
        record.lock().unwrap().push(argv);
        Box::pin(async {
            pacer_session_ops::opener::RunOutcome {
                code: 0,
                stdout: String::new(),
            }
        })
    });
    let deps = TerminalDeps::for_test(
        platform,
        env,
        Arc::new(|name| matches!(name, "open" | "tmux").then(|| format!("/stub/{name}"))),
        run,
    );
    (deps, seen)
}

fn request(target: OpenTarget) -> TerminalRequest {
    TerminalRequest {
        argv: vec!["codex".into(), "login".into()],
        env: BTreeMap::new(),
        title: "Sign in".into(),
        target,
        worktree: None,
        request_id: None,
    }
}

/// S5.5 scenario 7: a template with shell syntax is split into words; the words reach the
/// terminal app literally and nothing interprets them.
#[tokio::test]
async fn a_template_with_shell_syntax_is_split_into_literal_argv() {
    let dir = tempfile::tempdir().unwrap();
    let c = ctx(&dir);
    std::fs::write(
        c.pacer_home.join("strategy.yaml"),
        "planner: claude-code\naccounts:\n  claude: {kind: claude}\nterminal:\n  open: \"myterm --title 'a;b' x;touch$(pwned) {cmd}\"\n",
    )
    .unwrap();
    assert!(pacer_config::strategy::load_strategy(&c.pacer_home).is_ok());
    let (deps, seen) = recording_deps("darwin", BTreeMap::new());
    let opened = open_in_terminal(&c, request(OpenTarget::Terminal), &deps)
        .await
        .unwrap();
    assert!(opened.opened);
    let argv = seen.lock().unwrap().pop().unwrap();
    assert_eq!(&argv[..4], ["myterm", "--title", "a;b", "x;touch$(pwned)"]);
    assert_eq!(argv.len(), 5);
    assert!(argv[4].ends_with(".sh"), "{argv:?}");
    assert!(!dir.path().join("pwned").exists());
}

/// The Orca target is gone: `Auto` tries the terminal app, then tmux, and never runs `orca`.
#[tokio::test]
async fn auto_never_reaches_orca_and_falls_back_to_tmux() {
    let dir = tempfile::tempdir().unwrap();
    let env = BTreeMap::from([
        ("TMUX".to_owned(), "/tmp/tmux-1/default,1,0".to_owned()),
        (
            "SSH_CONNECTION".to_owned(),
            "10.0.0.1 1 10.0.0.2 22".to_owned(),
        ),
    ]);
    let (deps, seen) = recording_deps("linux", env);
    let opened = open_in_terminal(&ctx(&dir), request(OpenTarget::Auto), &deps)
        .await
        .unwrap();
    assert_eq!(opened.target, "tmux");
    let runs = seen.lock().unwrap().clone();
    assert!(runs.iter().all(|argv| argv[0] != "orca"), "{runs:?}");
    assert_eq!(runs.last().unwrap()[..2], ["tmux", "new-window"]);
}

/// SEC-2: a terminal app or tmux never receives what an executor is denied, any key, or the
/// host socket, from the service environment or from the request; the launch script is private.
#[tokio::test]
async fn launches_withhold_keys_credentials_and_the_host_socket() {
    let dir = tempfile::tempdir().unwrap();
    let c = ctx(&dir);
    std::fs::write(
        c.pacer_home.join("strategy.yaml"),
        "planner: claude-code\naccounts:\n  claude: {kind: claude}\nterminal:\n  open: \"myterm {cmd}\"\n",
    )
    .unwrap();
    let service = BTreeMap::from(
        [
            ("PATH", "/usr/bin:/bin"),
            ("HOME", "/home/someone"),
            ("TERM", "xterm-256color"),
            ("DISPLAY", ":99"),
            ("TMUX", "/tmp/tmux-1/default,1,0"),
            ("PACER_KEY_X", "key-value-x"),
            ("PACER_AUTH_TOKEN", "auth"),
            ("PACER_INTERNAL_TOKEN", "internal"),
            ("PACER_HOST_SOCKET", "/tmp/host.sock"),
            ("PACER_ADMISSION_LEASE", "lease"),
            ("CLAUDECODE", "1"),
        ]
        .map(|(k, v)| (k.to_owned(), v.to_owned())),
    );
    let seen_env: Arc<Mutex<Vec<BTreeMap<String, String>>>> = Arc::default();
    let record = seen_env.clone();
    let deps = TerminalDeps::for_test(
        "darwin",
        service,
        Arc::new(|name| (name == "open").then(|| "/stub/open".to_owned())),
        Arc::new(move |_argv, _timeout, env| {
            record.lock().unwrap().push(env);
            Box::pin(async {
                pacer_session_ops::opener::RunOutcome {
                    code: 0,
                    stdout: String::new(),
                }
            })
        }),
    );
    let mut asked = request(OpenTarget::Terminal);
    asked.env = BTreeMap::from([
        ("PACER_KEY_Y".to_owned(), "key-value-y".to_owned()),
        ("PACER_HOST_SOCKET".to_owned(), "/tmp/other.sock".to_owned()),
        ("FOO".to_owned(), "kept".to_owned()),
    ]);
    let opened = open_in_terminal(&c, asked, &deps).await.unwrap();
    assert!(opened.opened);
    let env = seen_env.lock().unwrap().pop().unwrap();
    // What a terminal needs survives the scrub.
    assert_eq!(
        env.keys().collect::<Vec<_>>(),
        ["DISPLAY", "HOME", "PATH", "TERM", "TMUX"],
        "{env:?}"
    );
    assert!(opened.command.contains("FOO=kept"), "{}", opened.command);
    assert!(
        !opened.command.contains("key-value-y"),
        "{}",
        opened.command
    );
    assert!(!opened.command.contains("other.sock"), "{}", opened.command);
    use std::os::unix::fs::PermissionsExt;
    let scripts = c.pacer_home.join("terminal");
    assert_eq!(
        std::fs::metadata(&scripts).unwrap().permissions().mode() & 0o777,
        0o700
    );
    for entry in std::fs::read_dir(&scripts).unwrap().flatten() {
        let body = std::fs::read_to_string(entry.path()).unwrap();
        assert!(!body.contains("key-value"), "{body}");
        assert_eq!(
            entry.metadata().unwrap().permissions().mode() & 0o777,
            0o700
        );
    }
}

/// Launch scripts older than an hour are pruned on the next open; fresh scripts and files that
/// are not `<uuid>.sh` launch scripts stay.
#[tokio::test]
async fn an_open_prunes_launch_scripts_older_than_an_hour() {
    let dir = tempfile::tempdir().unwrap();
    let c = ctx(&dir);
    std::fs::write(
        c.pacer_home.join("strategy.yaml"),
        "planner: claude-code\naccounts:\n  claude: {kind: claude}\nterminal:\n  open: \"myterm {cmd}\"\n",
    )
    .unwrap();
    let scripts = c.pacer_home.join("terminal");
    std::fs::create_dir_all(&scripts).unwrap();
    let old_at = std::time::SystemTime::now() - std::time::Duration::from_secs(2 * 3600);
    let make = |name: &str, aged: bool| {
        let path = scripts.join(name);
        let file = std::fs::File::create(&path).unwrap();
        if aged {
            file.set_modified(old_at).unwrap();
        }
        path
    };
    let stale = make("11111111-1111-4111-8111-111111111111.sh", true);
    let fresh = make("22222222-2222-4222-8222-222222222222.sh", false);
    let foreign = make("notes.txt", true);
    let (deps, _seen) = recording_deps("darwin", BTreeMap::new());
    assert!(
        open_in_terminal(&c, request(OpenTarget::Terminal), &deps)
            .await
            .unwrap()
            .opened
    );
    assert!(!stale.exists(), "an old launch script survived");
    assert!(fresh.exists());
    assert!(foreign.exists());
}
