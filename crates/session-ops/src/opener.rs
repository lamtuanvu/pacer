//! Built-in and external terminal opener (`src/terminal/open.ts`).
#![allow(clippy::result_large_err, clippy::type_complexity)]
use pacer_config::host::shell_quote;
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError},
};
use pacer_plugin_host::{Blocker, BlockerKind, WorkLease, begin_blocker};
use pacer_sessions::targets::split_argv;
use serde_json::Value;
use std::{
    collections::BTreeMap,
    future::Future,
    path::{Path, PathBuf},
    pin::Pin,
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OpenTarget {
    Auto,
    Orca,
    Terminal,
    Tmux,
    Builtin,
}

pub struct TerminalRequest {
    pub argv: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub title: String,
    pub target: OpenTarget,
    pub worktree: Option<PathBuf>,
    pub request_id: Option<String>,
}

#[derive(Debug, serde::Serialize)]
pub struct Opened {
    pub opened: bool,
    pub target: &'static str,
    pub command: String,
    #[serde(rename = "terminalId", skip_serializing_if = "Option::is_none")]
    pub terminal_id: Option<String>,
}

pub trait TerminalOpener: Send + Sync {
    fn open<'a>(
        &'a self,
        ctx: &'a Ctx,
        request: TerminalRequest,
    ) -> Pin<Box<dyn Future<Output = Result<Opened, CoreError>> + Send + 'a>>;
}

pub struct NativeTerminalOpener;

impl TerminalOpener for NativeTerminalOpener {
    fn open<'a>(
        &'a self,
        ctx: &'a Ctx,
        request: TerminalRequest,
    ) -> Pin<Box<dyn Future<Output = Result<Opened, CoreError>> + Send + 'a>> {
        Box::pin(async move {
            let deps = TerminalDeps::native(ctx);
            open_in_terminal(ctx, request, &deps).await
        })
    }
}

/// Injectable process environment for terminal launching (mirrors TS `TerminalDeps`).
pub struct TerminalDeps {
    pub platform: &'static str,
    pub env: BTreeMap<String, String>,
    which: Arc<dyn Fn(&str) -> Option<String> + Send + Sync>,
    run: Arc<
        dyn Fn(
                Vec<String>,
                u64,
                BTreeMap<String, String>,
            ) -> Pin<Box<dyn Future<Output = RunOutcome> + Send>>
            + Send
            + Sync,
    >,
    orca_available: Arc<dyn Fn() -> Pin<Box<dyn Future<Output = bool> + Send>> + Send + Sync>,
}

#[derive(Debug, Clone)]
pub struct RunOutcome {
    pub code: i32,
    pub stdout: String,
}

impl TerminalDeps {
    pub fn native(ctx: &Ctx) -> Self {
        let env: BTreeMap<String, String> = ctx
            .env
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        let path = env.get("PATH").cloned().unwrap_or_default();
        let which_path = path.clone();
        let which_orca = path.clone();
        let env_orca = env.clone();
        let run: Arc<
            dyn Fn(
                    Vec<String>,
                    u64,
                    BTreeMap<String, String>,
                ) -> Pin<Box<dyn Future<Output = RunOutcome> + Send>>
                + Send
                + Sync,
        > = Arc::new(|argv, timeout_ms, run_env| Box::pin(run_process(argv, timeout_ms, run_env)));
        let run_orca = run.clone();
        Self {
            platform: if cfg!(target_os = "macos") {
                "darwin"
            } else if cfg!(target_os = "linux") {
                "linux"
            } else {
                "unknown"
            },
            env,
            which: Arc::new(move |name| resolve_on_path(name, &which_path)),
            run,
            orca_available: Arc::new(move || {
                let run = run_orca.clone();
                let env = env_orca.clone();
                let path = which_orca.clone();
                Box::pin(async move {
                    if resolve_on_path("orca", &path).is_none() {
                        return false;
                    }
                    let outcome = run(
                        vec!["orca".into(), "status".into(), "--json".into()],
                        15_000,
                        viewer_env(&env),
                    )
                    .await;
                    if outcome.code != 0 {
                        return false;
                    }
                    let reply: Value =
                        serde_json::from_str(outcome.stdout.trim()).unwrap_or(Value::Null);
                    reply["ok"] == true
                        && reply["result"]["runtime"]["state"] == "ready"
                        && reply["result"]["runtime"]["reachable"] == true
                })
            }),
        }
    }

    pub fn for_test(
        platform: &'static str,
        env: BTreeMap<String, String>,
        which: Arc<dyn Fn(&str) -> Option<String> + Send + Sync>,
        run: Arc<
            dyn Fn(
                    Vec<String>,
                    u64,
                    BTreeMap<String, String>,
                ) -> Pin<Box<dyn Future<Output = RunOutcome> + Send>>
                + Send
                + Sync,
        >,
        orca_available: Arc<dyn Fn() -> Pin<Box<dyn Future<Output = bool> + Send>> + Send + Sync>,
    ) -> Self {
        Self {
            platform,
            env,
            which,
            run,
            orca_available,
        }
    }

    pub fn which(&self, name: &str) -> Option<String> {
        (self.which)(name)
    }

    pub async fn run(&self, argv: Vec<String>, timeout_ms: u64) -> RunOutcome {
        let env = viewer_env(&self.env);
        (self.run)(argv, timeout_ms, env).await
    }

    pub async fn orca_available(&self) -> bool {
        (self.orca_available)().await
    }
}

pub async fn open(
    ctx: &Ctx,
    argv: Vec<String>,
    title: String,
    app: bool,
) -> Result<Value, CoreError> {
    let request = TerminalRequest {
        argv,
        env: BTreeMap::new(),
        title,
        target: if app {
            OpenTarget::Builtin
        } else {
            OpenTarget::Auto
        },
        worktree: None,
        request_id: None,
    };
    let opened = NativeTerminalOpener.open(ctx, request).await?;
    serde_json::to_value(opened).map_err(|error| CoreError::new(Code::Internal, error.to_string()))
}

pub async fn open_in_terminal(
    ctx: &Ctx,
    request: TerminalRequest,
    deps: &TerminalDeps,
) -> Result<Opened, CoreError> {
    if request.argv.is_empty() {
        return Err(CoreError::new(
            Code::InvalidInput,
            "terminal command is empty",
        ));
    }
    if request.target == OpenTarget::Builtin {
        return open_builtin(ctx, request).await;
    }
    for name in request.env.keys() {
        if !valid_env_name(name) {
            return Err(CoreError::new(
                Code::InvalidInput,
                "invalid environment variable name",
            ));
        }
    }
    let _ = std::fs::create_dir_all(&ctx.pacer_home);
    let operation_id = uuid::Uuid::new_v4().to_string();
    let operation = begin_blocker(
        &ctx.pacer_home,
        Blocker {
            kind: BlockerKind::Operation,
            id: operation_id,
            label: "Opening terminal".into(),
        },
    )
    .map_err(admission_conflict)?;
    operation.claim().map_err(admission_conflict)?;
    let result = open_admitted(ctx, request, deps).await;
    let _ = operation.finish();
    result
}

/// Exact launch script body from `open.ts:64-75`, with `command`, receipt dir and lease substituted.
pub fn launch_script_contents(command: &str, receipt_dir: &str, lease: &str) -> String {
    format!(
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
        shell_quote(receipt_dir),
        shell_quote(lease),
    )
}

async fn open_admitted(
    ctx: &Ctx,
    request: TerminalRequest,
    deps: &TerminalDeps,
) -> Result<Opened, CoreError> {
    for name in request.env.keys() {
        if !valid_env_name(name) {
            return Err(CoreError::new(
                Code::InvalidInput,
                "invalid environment variable name",
            ));
        }
    }
    let mut assignments = Vec::new();
    for (name, value) in &request.env {
        assignments.push(format!("{name}={}", shell_quote(value)));
    }
    let command = if assignments.is_empty() {
        shell_command(&request.argv)
    } else {
        format!("{} {}", assignments.join(" "), shell_command(&request.argv))
    };

    let terminal_dir = ctx.pacer_home.join("terminal");
    ensure_private_dir(&terminal_dir)?;
    prune_old_scripts(&terminal_dir)?;

    let targets = match request.target {
        OpenTarget::Auto => vec![
            LaunchTarget::Orca,
            LaunchTarget::Terminal,
            LaunchTarget::Tmux,
        ],
        OpenTarget::Orca => vec![LaunchTarget::Orca],
        OpenTarget::Terminal => vec![LaunchTarget::Terminal],
        OpenTarget::Tmux => vec![LaunchTarget::Tmux],
        OpenTarget::Builtin => vec![],
    };

    for target in targets {
        if try_launch_target(ctx, deps, target, &request, &terminal_dir, &command).await {
            let name = match target {
                LaunchTarget::Orca => "orca",
                LaunchTarget::Terminal => "terminal",
                LaunchTarget::Tmux => "tmux",
            };
            return Ok(Opened {
                opened: true,
                target: name,
                command: command.clone(),
                terminal_id: None,
            });
        }
    }

    Ok(Opened {
        opened: false,
        target: "none",
        command,
        terminal_id: None,
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LaunchTarget {
    Orca,
    Terminal,
    Tmux,
}

async fn try_launch_target(
    ctx: &Ctx,
    deps: &TerminalDeps,
    target: LaunchTarget,
    request: &TerminalRequest,
    terminal_dir: &Path,
    command: &str,
) -> bool {
    match target {
        LaunchTarget::Orca => try_orca(ctx, deps, request, terminal_dir, command).await,
        LaunchTarget::Terminal | LaunchTarget::Tmux => {
            try_local_terminal(ctx, deps, target, request, terminal_dir, command).await
        }
    }
}

async fn try_orca(
    ctx: &Ctx,
    deps: &TerminalDeps,
    request: &TerminalRequest,
    terminal_dir: &Path,
    command: &str,
) -> bool {
    if !deps.orca_available().await {
        return false;
    }
    let mut selector = request
        .worktree
        .as_ref()
        .map(|p| p.to_string_lossy().into_owned());
    if selector.is_none() {
        let outcome = deps
            .run(
                vec![
                    "orca".into(),
                    "worktree".into(),
                    "show".into(),
                    "--worktree".into(),
                    "active".into(),
                    "--json".into(),
                ],
                5_000,
            )
            .await;
        if outcome.code != 0 {
            return false;
        }
        let reply: Value = serde_json::from_str(&outcome.stdout).unwrap_or(Value::Null);
        if reply["ok"] == true
            && let Some(id) = reply["result"]["worktree"]["id"].as_str()
        {
            selector = Some(format!("id:{id}"));
        }
    }
    let Some(selector) = selector else {
        return false;
    };
    let script = match write_launch_script(ctx, request, terminal_dir, command) {
        Ok(script) => script,
        Err(_) => return false,
    };
    let outcome = deps
        .run(
            vec![
                "orca".into(),
                "terminal".into(),
                "create".into(),
                "--worktree".into(),
                selector,
                "--title".into(),
                request.title.clone(),
                "--command".into(),
                shell_quote(&script),
                "--json".into(),
            ],
            5_000,
        )
        .await;
    if outcome.code != 0 {
        return false;
    }
    let reply: Value = serde_json::from_str(&outcome.stdout).unwrap_or(Value::Null);
    reply["ok"] == true && reply["result"]["terminal"]["handle"].is_string()
}

async fn try_local_terminal(
    ctx: &Ctx,
    deps: &TerminalDeps,
    target: LaunchTarget,
    request: &TerminalRequest,
    terminal_dir: &Path,
    command: &str,
) -> bool {
    let argv = match build_local_argv(ctx, deps, target, request, terminal_dir, command).await {
        Some(argv) => argv,
        None => return false,
    };
    deps.run(argv, 5_000).await.code == 0
}

async fn build_local_argv(
    ctx: &Ctx,
    deps: &TerminalDeps,
    target: LaunchTarget,
    request: &TerminalRequest,
    terminal_dir: &Path,
    command: &str,
) -> Option<Vec<String>> {
    if target == LaunchTarget::Tmux {
        if !deps.env.contains_key("TMUX") || deps.which("tmux").is_none() {
            return None;
        }
        let script = write_launch_script(ctx, request, terminal_dir, command).ok()?;
        return Some(vec![
            "tmux".into(),
            "new-window".into(),
            shell_quote(&script),
        ]);
    }
    if deps.platform == "darwin" {
        deps.which("open")?;
        let script = write_launch_script(ctx, request, terminal_dir, command).ok()?;
        let (app, template) = darwin_terminal_selection(ctx, deps);
        if let Some(template) = template {
            return Some(
                split_argv(&template)
                    .ok()?
                    .into_iter()
                    .map(|arg| arg.replace("{cmd}", &script))
                    .collect(),
            );
        }
        return Some(vec!["open".into(), "-a".into(), app, script]);
    }
    if deps.platform == "linux" {
        let script = write_launch_script(ctx, request, terminal_dir, command).ok()?;
        let selected = linux_terminal_open(ctx);
        if selected.is_none() && deps.which("x-terminal-emulator").is_none() {
            return None;
        }
        let selected = selected.unwrap_or_else(|| "x-terminal-emulator".into());
        if selected.contains("{cmd}") {
            return Some(
                split_argv(&selected)
                    .ok()?
                    .into_iter()
                    .map(|arg| arg.replace("{cmd}", &script))
                    .collect(),
            );
        }
        let linux: [(&str, &[&str]); 6] = [
            ("ghostty", &["ghostty", "-e"]),
            ("wezterm", &["wezterm", "start", "--"]),
            ("kitty", &["kitty"]),
            ("alacritty", &["alacritty", "-e"]),
            ("gnome-terminal", &["gnome-terminal", "--"]),
            ("x-terminal-emulator", &["x-terminal-emulator", "-e"]),
        ];
        for (name, prefix) in linux {
            if name == selected {
                let mut argv: Vec<String> = prefix.iter().map(|s| (*s).into()).collect();
                argv.push(script);
                return Some(argv);
            }
        }
        return Some(vec!["x-terminal-emulator".into(), "-e".into(), script]);
    }
    None
}

fn darwin_terminal_selection(ctx: &Ctx, deps: &TerminalDeps) -> (String, Option<String>) {
    let names = [
        ("terminal-app", "Terminal"),
        ("iterm", "iTerm"),
        ("ghostty", "Ghostty"),
        ("wezterm", "WezTerm"),
        ("kitty", "kitty"),
        ("alacritty", "Alacritty"),
    ];
    let detected = detect_terminal(ctx, deps.platform);
    let mut app = names
        .iter()
        .find_map(|(preset, app)| {
            (detected.as_deref() == Some(*preset)).then(|| (*app).to_string())
        })
        .unwrap_or_else(|| "Terminal".into());
    let mut template = None;
    if let Ok(strategy) = pacer_config::strategy::load_strategy(&ctx.pacer_home) {
        if let Some(raw_app) = strategy["terminal"]["app"].as_str()
            && ["Terminal", "iTerm", "Ghostty"].contains(&raw_app)
        {
            app = raw_app.into();
        }
        let open = strategy["terminal"]["open"].as_str();
        let selected = match open {
            Some("auto") => detect_terminal(ctx, deps.platform),
            other => other.map(str::to_owned),
        };
        if let Some(selected) = selected {
            if let Some((_, mapped)) = names.iter().find(|(preset, _)| *preset == selected) {
                app = (*mapped).into();
            } else if selected.contains("{cmd}") {
                template = Some(selected);
            }
        } else if let Some(open) = open
            && open.contains("{cmd}")
        {
            template = Some(open.into());
        }
    }
    (app, template)
}

fn linux_terminal_open(ctx: &Ctx) -> Option<String> {
    let Ok(strategy) = pacer_config::strategy::load_strategy(&ctx.pacer_home) else {
        return None;
    };
    let open = strategy["terminal"]["open"].as_str()?;
    if open == "auto" {
        return detect_terminal(ctx, "linux");
    }
    Some(open.into())
}

fn write_launch_script(
    ctx: &Ctx,
    request: &TerminalRequest,
    terminal_dir: &Path,
    command: &str,
) -> Result<String, CoreError> {
    let session_id = uuid::Uuid::new_v4().to_string();
    let lease = WorkLease::begin(&ctx.pacer_home, &session_id, &request.title)
        .map_err(admission_conflict)?;
    let receipt_dir = ctx
        .pacer_home
        .join("desktop-updates")
        .join(format!("terminal-{}", lease.id()));
    if let Err(error) = (|| {
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&receipt_dir)?;
        Ok::<(), std::io::Error>(())
    })() {
        let _ = lease.finish_unlaunched();
        return Err(CoreError::new(Code::Internal, error.to_string()));
    }
    if let Err(err) = lease.attach_run_evidence(&receipt_dir) {
        let _ = lease.finish_unlaunched();
        return Err(admission_conflict(err));
    }
    let script_name = format!("{}.sh", uuid::Uuid::new_v4());
    let script_path = terminal_dir.join(script_name);
    let contents = launch_script_contents(command, &receipt_dir.to_string_lossy(), lease.id());
    let write_result = (|| {
        use std::io::Write;
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o700)
            .open(&script_path)?;
        file.write_all(contents.as_bytes())?;
        std::fs::set_permissions(&script_path, std::fs::Permissions::from_mode(0o700))?;
        Ok::<(), std::io::Error>(())
    })();
    if let Err(error) = write_result {
        let _ = lease.finish_unlaunched();
        return Err(CoreError::new(Code::Internal, error.to_string()));
    }
    if let Err(err) = lease.mark_launch_started() {
        let _ = lease.finish_unlaunched();
        return Err(admission_conflict(err));
    }
    Ok(script_path.to_string_lossy().into_owned())
}

async fn open_builtin(ctx: &Ctx, request: TerminalRequest) -> Result<Opened, CoreError> {
    let request_id = request
        .request_id
        .clone()
        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    let title = request.title.clone();
    let cwd = ctx.home.to_string_lossy().into_owned();
    let presented = crate::terminals::create_action_terminal(
        ctx,
        &request_id,
        &title,
        &cwd,
        request.argv.clone(),
        Some(request.env),
    )
    .await?;
    Ok(Opened {
        opened: true,
        target: "builtin",
        command: shell_command(&request.argv),
        terminal_id: presented["id"].as_str().map(str::to_owned),
    })
}

fn valid_env_name(name: &str) -> bool {
    name.chars().enumerate().all(|(index, ch)| {
        if index == 0 {
            ch.is_ascii_alphabetic() || ch == '_'
        } else {
            ch.is_ascii_alphanumeric() || ch == '_'
        }
    })
}

fn shell_command(argv: &[String]) -> String {
    argv.iter()
        .map(|arg| shell_quote(arg))
        .collect::<Vec<_>>()
        .join(" ")
}

fn viewer_env(env: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    env.iter()
        .filter(|(key, _)| *key != "PACER_HOST_SOCKET")
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
}

fn has_desktop(env: &BTreeMap<String, String>, platform: &str) -> bool {
    if env.contains_key("SSH_CONNECTION")
        || env.contains_key("SSH_CLIENT")
        || env.contains_key("SSH_TTY")
    {
        return false;
    }
    platform == "darwin" || env.contains_key("DISPLAY") || env.contains_key("WAYLAND_DISPLAY")
}

fn detect_terminal(ctx: &Ctx, platform: &str) -> Option<String> {
    let env: BTreeMap<String, String> = ctx
        .env
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    detect_terminal_env(&env, platform)
}

fn detect_terminal_env(env: &BTreeMap<String, String>, platform: &str) -> Option<String> {
    if !has_desktop(env, platform) {
        return None;
    }
    let program = env
        .get("TERM_PROGRAM")
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    let names = [
        ("ghostty", "ghostty"),
        ("iterm", "iterm"),
        ("iterm.app", "iterm"),
        ("itermapp", "iterm"),
        ("apple_terminal", "terminal-app"),
        ("wezterm", "wezterm"),
        ("kitty", "kitty"),
        ("alacritty", "alacritty"),
    ];
    for (key, preset) in names {
        if program == key {
            return Some(preset.into());
        }
    }
    if platform == "darwin" {
        for (app, preset) in [
            ("Ghostty", "ghostty"),
            ("iTerm", "iterm"),
            ("Terminal", "terminal-app"),
        ] {
            for base in ["/Applications", "/System/Applications/Utilities"] {
                if Path::new(base).join(format!("{app}.app")).exists() {
                    return Some(preset.into());
                }
            }
        }
    }
    if !env.contains_key("DISPLAY") && !env.contains_key("WAYLAND_DISPLAY") {
        return None;
    }
    for bin in [
        "ghostty",
        "wezterm",
        "kitty",
        "alacritty",
        "gnome-terminal",
        "x-terminal-emulator",
    ] {
        if resolve_on_path(bin, env.get("PATH").map(String::as_str).unwrap_or_default()).is_some() {
            return Some(bin.into());
        }
    }
    None
}

fn ensure_private_dir(dir: &Path) -> Result<(), CoreError> {
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .map_err(|error| CoreError::new(Code::Internal, error.to_string()))
}

fn prune_old_scripts(dir: &Path) -> Result<(), CoreError> {
    let Ok(read) = std::fs::read_dir(dir) else {
        return Ok(());
    };
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64);
    for entry in read.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') || !name.ends_with(".sh") {
            continue;
        }
        let Ok(meta) = entry.metadata() else { continue };
        let Ok(modified) = meta.modified() else {
            continue;
        };
        let Ok(age_ms) = modified.duration_since(UNIX_EPOCH) else {
            continue;
        };
        if now.saturating_sub(age_ms.as_millis() as i64) >= 3_600_000 {
            let _ = std::fs::remove_file(entry.path());
        }
    }
    Ok(())
}

fn resolve_on_path(name: &str, path: &str) -> Option<String> {
    for dir in path.split(':').filter(|d| !d.is_empty()) {
        let candidate = Path::new(dir).join(name);
        if candidate.is_file() {
            return candidate.to_str().map(str::to_owned);
        }
    }
    None
}

async fn run_process(
    argv: Vec<String>,
    timeout_ms: u64,
    env: BTreeMap<String, String>,
) -> RunOutcome {
    if argv.is_empty() {
        return RunOutcome {
            code: 1,
            stdout: String::new(),
        };
    }
    let mut command = tokio::process::Command::new(&argv[0]);
    command.args(&argv[1..]);
    command.env_clear();
    for (key, value) in env {
        command.env(key, value);
    }
    let child = match command.stdout(std::process::Stdio::piped()).spawn() {
        Ok(child) => child,
        Err(_) => {
            return RunOutcome {
                code: 1,
                stdout: String::new(),
            };
        }
    };
    let output = tokio::time::timeout(
        std::time::Duration::from_millis(timeout_ms),
        child.wait_with_output(),
    )
    .await;
    match output {
        Ok(Ok(output)) => RunOutcome {
            code: output.status.code().unwrap_or(1),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        },
        _ => RunOutcome {
            code: 1,
            stdout: String::new(),
        },
    }
}

fn admission_conflict(err: pacer_plugin_host::BrokerError) -> CoreError {
    let message = match err {
        pacer_plugin_host::BrokerError::Effect(msg) => msg,
        pacer_plugin_host::BrokerError::Invalid(_) => "Desktop work lease owner changed".into(),
        other => other.to_string(),
    };
    CoreError::new(Code::Conflict, message)
}
