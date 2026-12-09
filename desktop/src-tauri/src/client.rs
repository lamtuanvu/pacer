use crate::{link, logic, logic::same_path, profile, Shell};
use futures_util::StreamExt;
use reqwest::{Client, Url};
use serde_json::Value;
use std::{
    path::{Path, PathBuf},
    sync::atomic::Ordering,
    time::Duration,
};
use tauri::{AppHandle, Manager};
use tokio::process::Command;

pub(crate) fn pacer_home() -> PathBuf {
    std::env::var_os("PACER_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".pacer")
        })
}

fn executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    path.metadata()
        .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

/// The CLI packaged in this app bundle (`Contents/Resources/pacer`), only when the
/// complete signed bundle layout validates.
pub(crate) fn bundled_binary() -> Option<PathBuf> {
    let current = std::env::current_exe().ok()?;
    match pacer_desktop::packaging::packaged_cli(&current) {
        Ok(path) => path.filter(|path| executable(path)),
        Err(error) => {
            // Asked on every lifecycle pass: say it once per launch.
            static LOGGED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
            if !LOGGED.swap(true, Ordering::SeqCst) {
                desktop_log!("{error}");
            }
            None
        }
    }
}

/// Discovery runs on every onboarding pass; scan each executable only when it changes.
fn desktop_executable(path: &Path) -> bool {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};
    type Seen = HashMap<PathBuf, (u64, Option<std::time::SystemTime>, bool)>;
    static SEEN: OnceLock<Mutex<Seen>> = OnceLock::new();
    let Ok(metadata) = path.metadata() else {
        return false;
    };
    let key = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let stamp = (metadata.len(), metadata.modified().ok());
    let seen = SEEN.get_or_init(Default::default);
    if let Some(&(len, modified, desktop)) = seen.lock().unwrap().get(&key) {
        if (len, modified) == stamp {
            return desktop;
        }
    }
    let desktop = pacer_desktop::packaging::is_desktop_executable(&key);
    seen.lock().unwrap().insert(key, (stamp.0, stamp.1, desktop));
    desktop
}

fn external_binary(path: &str, home: &Path, bundled: Option<&Path>) -> Option<PathBuf> {
    logic::candidates(path, home).into_iter().find(|candidate| {
        executable(candidate)
            // A desktop executable on PATH is never a CLI: running it boots another GUI.
            && !desktop_executable(candidate)
            && bundled.is_none_or(|bundled| {
                !same_path(candidate, bundled)
                    && !(candidate == &link::link_path(home)
                        && link::state(home, bundled) == link::LinkState::Ours)
            })
    })
}

/// `PACER_BIN` for a run of the app's CLI: the bundle path itself, never the terminal link
/// to it, so a `service install` registers the app's CLI (ADR 0021) and service sync finds
/// it registered there on the next launch. A run of another CLI keeps its own.
fn install_binary(bundled: Option<&Path>, selected: &Path) -> Option<PathBuf> {
    bundled
        .filter(|bundled| same_path(selected, bundled))
        .map(Path::to_owned)
}

fn consent_choice(config: &Path) -> (bool, bool) {
    let file = config.join("consent.json");
    let keep = std::fs::read(&file)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .is_some_and(|record| record["keep"] == true);
    (file.exists(), keep)
}

/// A service registered to another executable than this app's CLI, which the user may move
/// to the app ("Use the app's service", ADR 0036). Offered only while the app is not the
/// recorded owner; an owner's service follows the app without asking.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub(crate) struct TakeoverCandidate {
    /// The registered program, as the job names it.
    pub(crate) program: PathBuf,
    /// SHA-256 of the program's contents: a "Not now" holds only for this build.
    pub(crate) sha256: String,
    pub(crate) label: String,
    pub(crate) port: u16,
    pub(crate) home: PathBuf,
}

/// The first program argument of the loaded service job, unless the job belongs to another
/// pacer home or port. `None` when nothing is loaded or it cannot be read.
#[cfg(target_os = "macos")]
async fn loaded_program(home: &Path, port: u16) -> Option<PathBuf> {
    let args = launchctl_args("print").ok()?;
    let output = manager_output("/bin/launchctl", &args).await.ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let default_home = PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".pacer");
    logic::loaded_program(&text, home, port, &default_home)
}
#[cfg(not(target_os = "macos"))]
async fn loaded_program(_home: &Path, _port: u16) -> Option<PathBuf> {
    None
}

/// The program's SHA-256, cached by path, size and modification time so a reconnect does
/// not hash the same file again.
fn program_digest(path: &Path) -> Option<String> {
    use sha2::Digest;
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};
    type Seen = HashMap<PathBuf, (u64, Option<std::time::SystemTime>, String)>;
    static SEEN: OnceLock<Mutex<Seen>> = OnceLock::new();
    let key = std::fs::canonicalize(path).ok()?;
    let metadata = key.metadata().ok()?;
    let stamp = (metadata.len(), metadata.modified().ok());
    let seen = SEEN.get_or_init(Default::default);
    if let Some((len, modified, digest)) = seen.lock().unwrap().get(&key) {
        if (*len, *modified) == stamp {
            return Some(digest.clone());
        }
    }
    let digest = format!("{:x}", sha2::Sha256::digest(std::fs::read(&key).ok()?));
    seen.lock().unwrap().insert(key, (stamp.0, stamp.1, digest.clone()));
    Some(digest)
}

/// The service "Use the app's service" would move, when there is one: the app is not the
/// recorded owner and the loaded job runs another executable than this app's CLI.
async fn detect_takeover(pacer_home: &Path) -> Option<TakeoverCandidate> {
    let bundled = bundled_binary()?;
    if crate::service_sync::owns(pacer_home, &bundled) {
        return None;
    }
    let program = loaded_program(pacer_home, service_port()).await?;
    if logic::same_program(&program, &bundled) {
        return None;
    }
    let sha256 = program_digest(&program)?;
    Some(TakeoverCandidate {
        program,
        sha256,
        label: service_label(),
        port: service_port(),
        home: pacer_home.to_owned(),
    })
}

/// The service job's label: `com.pacer.serve`, or a fixture lease's own label.
fn service_label() -> String {
    pacer_desktop::build_config::fixture_policy()
        .map(|policy| policy.service_label)
        .unwrap_or_else(|| "com.pacer.serve".into())
}

/// Whether the owner's loaded service job runs another executable than this app's CLI
/// (ADR 0036): a CLI install, a formula, or a terminal link that no longer resolves to the
/// app's CLI. Service sync then registers it to the app. Unknown (nothing loaded,
/// unreadable) is not "elsewhere".
async fn registered_elsewhere(pacer_home: &Path) -> bool {
    let Some(bundled) = bundled_binary() else { return false };
    loaded_program(pacer_home, service_port())
        .await
        .is_some_and(|program| !logic::is_app_program(&program, &bundled))
}

/// The consent on record chose the app's service (not "Keep mine").
pub(crate) fn consented_to_app_service(config: &Path) -> bool {
    let (consented, keep) = consent_choice(config);
    consented && !keep
}

/// Takeover (ADR 0036): the app becomes the recorded owner and, when asked, the terminal
/// command. Nothing else happens here: service sync then sees a service registered to
/// another executable, pauses its work and registers the service to the app's CLI.
async fn execute_takeover(app: &AppHandle, relink: bool) -> Result<(), String> {
    let bundled = bundled_binary().ok_or("The bundled pacer command is missing")?;
    let user_home = required_home(std::env::var_os("HOME").as_deref())?;
    let config = app.path().app_config_dir().map_err(|error| error.to_string())?;
    // The user moved the service to the app, so "Keep mine" no longer describes it.
    let (_, keep) = consent_choice(&config);
    if keep {
        write_consent(&config, false, false)?;
    }
    crate::owner::claim_desktop_ownership(&pacer_home(), &bundled, std::time::SystemTime::now())?;
    app.state::<Shell>().took_over.store(true, Ordering::SeqCst);
    desktop_log!("pacer lifecycle: the app owns the installation; its service sync takes over the service");
    if relink {
        match link::take_over_terminal(&user_home, &bundled, std::time::SystemTime::now()) {
            Ok(Some(_)) => desktop_log!("pacer lifecycle: the terminal command now runs the app's CLI; the previous one is kept as a backup"),
            Ok(None) => {}
            Err(error) => {
                desktop_log!("pacer lifecycle: takeover terminal relink failed: {error}");
                #[cfg(not(feature = "ota-fixture"))]
                {
                    let (title, body) = logic::TAKEOVER_RELINK_FAILED;
                    crate::notify(
                        app,
                        crate::notifications::Notification {
                            title: title.into(),
                            body: body.into(),
                            route: "#/".into(),
                            actions: Vec::new(),
                            key: None,
                            client_id: None,
                        },
                    );
                }
            }
        }
    }
    *app.state::<Shell>().takeover.lock().unwrap() = None;
    Ok(())
}

async fn count_session_work(session: &Session) -> (Option<usize>, Option<usize>) {
    let task_count = tokio::time::timeout(Duration::from_secs(3), count_active_tasks(session))
        .await
        .ok()
        .flatten();
    let terminal_count = tokio::time::timeout(Duration::from_secs(2), session.op("terminal.list", &serde_json::json!({})))
        .await
        .ok()
        .and_then(Result::ok)
        .and_then(|value| value.as_array().map(|rows| rows.iter().filter(|row| row["live"] == true).count()));
    (task_count, terminal_count)
}

/// Registers the owned service to this app's CLI outside any session `select!`, so the
/// child is not killed mid-install. Running work is paused first and resumed by the new
/// service (ADR 0034 decision 7); an old service without `work.pause` is replaced anyway,
/// and its interrupted work resumes as after a crash.
async fn perform_owned_service_restart(app: &AppHandle, cli: &Cli) {
    let Some(bundled) = bundled_binary() else {
        desktop_log!("pacer lifecycle: owned service restart failed: bundled pacer CLI is missing");
        owned_install_failed(app, "the app's bundled pacer command is missing", true);
        crate::recovery(app, "starting");
        return;
    };
    let restart_cli = Cli {
        binary: bundled,
        path: cli.path.clone(),
        pacer_home: cli.pacer_home.clone(),
    };
    pause_running_work().await;
    desktop_log!("pacer lifecycle: installing the owned service from app {}", env!("CARGO_PKG_VERSION"));
    match restart_cli
        // `install` also loads a job that is not loaded; `restart` fails on one.
        .run_timeout(&["service", "install"], Duration::from_secs(150))
        .await
    {
        Ok(_) => {
            desktop_log!("pacer lifecycle: owned service restart succeeded; reconnecting");
            app.state::<Shell>().owned_install.lock().unwrap().succeeded();
            crate::recovery(app, "starting");
        }
        Err(error) => {
            desktop_log!("pacer lifecycle: owned service restart failed: {error}; keeping the current service and retrying after a wait");
            resume_paused_work().await;
            owned_install_failed(app, &error, false);
            // The old service still answers: reconnect to it. Settings shows the failure.
            crate::recovery(app, "starting");
        }
    }
}

/// Records a failed owned install and its wait (ADR 0034 service sync). The app keeps using
/// the service that answers; Settings → Updates shows the reason with **Try again**, and the
/// first failure of a run is also a notification. A missing bundled CLI (`for_good`) is not
/// retried: only reinstalling pacer fixes it.
fn owned_install_failed(app: &AppHandle, error: &str, for_good: bool) {
    let shell = app.state::<Shell>();
    let (first, reason, headline) = {
        let mut install = shell.owned_install.lock().unwrap();
        let first = if for_good { install.failed_for_good(error) } else { install.failed(std::time::Instant::now(), error) };
        match install.retry_in(std::time::Instant::now()) {
            Some(seconds) => desktop_log!("pacer lifecycle: the next owned install tries in {seconds} s"),
            None => desktop_log!("pacer lifecycle: no automatic owned install until pacer is reinstalled or Try again"),
        }
        (first, logic::owned_install_reason(&install), logic::owned_install_headline(&install))
    };
    // The wait, not the once-per-launch mark, limits the next try (`watch_owned_install_retry`).
    shell.service_restart_attempted_pairs.lock().unwrap().clear();
    if first {
        #[cfg(not(feature = "ota-fixture"))]
        crate::notify(
            app,
            crate::notifications::Notification {
                title: headline.into(),
                body: reason.into(),
                route: "#/settings/updates".into(),
                actions: Vec::new(),
                key: None,
                client_id: None,
            },
        );
    }
}

/// Whether an owned install is due for the connected service: a version that differs from the
/// app, an unloaded job, or (for the owner) a job registered to another executable.
async fn owned_restart_decision(
    cli: &Cli,
    live_service: Option<&str>,
    job_state: logic::JobState,
    already_attempted: bool,
) -> (logic::ServiceRestartDecision, bool) {
    let owner = recorded_owner(&cli.pacer_home);
    let owned_job = !owner && owned_service_restartable(&cli.pacer_home).await;
    let elsewhere = owner && registered_elsewhere(&cli.pacer_home).await;
    let decision = logic::service_restart_decision(logic::ServiceRestartInput {
        app: env!("CARGO_PKG_VERSION"),
        live_service,
        job_state,
        owner,
        owned: owned_job,
        registered_elsewhere: elsewhere,
        attached: matches!(job_state, logic::JobState::Foreign),
        already_attempted,
    });
    (decision, elsewhere)
}

/// An app bundle whose own CLI is missing runs on the terminal's copy, which it cannot move
/// the service to: once that is confirmed (`logic::MissingCli`), say that only reinstalling
/// pacer fixes it. Called at start and every few seconds while connected, so the minute's
/// second check also happens when the app never leaves its session.
fn check_missing_cli(app: &AppHandle, missing: bool) {
    let updating = app
        .try_state::<crate::app_update::AppUpdate>()
        .is_some_and(|updates| updates.state().phase == crate::app_update::Phase::Installing)
        || crate::relaunch_pending(app);
    let confirmed = app.state::<Shell>().missing_cli.lock().unwrap().observe(missing, updating, std::time::Instant::now());
    if confirmed && !app.state::<Shell>().owned_install.lock().unwrap().needs_reinstall() {
        owned_install_failed(app, "this app's bundled pacer command is missing or incomplete", true);
    }
}

fn running_bundle_app() -> bool {
    std::env::current_exe().ok().is_some_and(|exe| exe.to_string_lossy().contains(".app/Contents/MacOS/"))
}

/// While connected after a failed owned install: when its wait ends (or Try again clears it),
/// decide again and end the session for the install, or clear the failure if the service no
/// longer needs one. Work is paused only by the install itself.
async fn watch_owned_install_retry(app: &AppHandle, cli: &Cli, session: &Session) -> Result<(), String> {
    let bundle_app = running_bundle_app();
    let mut ticks: u32 = 0;
    loop {
        tokio::time::sleep(Duration::from_secs(2)).await;
        // Every 10 s is plenty for the minute-long missing-CLI confirmation.
        ticks = ticks.wrapping_add(1);
        if bundle_app && ticks % 5 == 0 {
            check_missing_cli(app, bundled_binary().is_none());
        }
        let due = {
            let shell = app.state::<Shell>();
            let install = shell.owned_install.lock().unwrap();
            install.failing() && !install.holds(std::time::Instant::now())
        };
        if !due {
            continue;
        }
        let (job, _) = job_state(&cli.pacer_home, service_port()).await;
        let (decision, _) = owned_restart_decision(cli, session.service_version(), job, false).await;
        if decision == logic::ServiceRestartDecision::Restart {
            desktop_log!("pacer lifecycle: retrying the owned service install");
            return Err("owned-service-restart-ready".into());
        }
        desktop_log!("pacer lifecycle: the service no longer needs the owned install; clearing its failure");
        app.state::<Shell>().owned_install.lock().unwrap().succeeded();
    }
}

fn missing_link(home: &Path, bundled: Option<&Path>, config: &Path) -> bool {
    let (consented, keep) = consent_choice(config);
    logic::relink_needed(
        consented,
        keep,
        bundled.is_some(),
        bundled.is_some_and(|binary| link::state(home, binary) == link::LinkState::Missing),
    )
}

fn recreate_link(home: &Path, bundled: &Path, config: &Path) -> Result<(), String> {
    if !missing_link(home, Some(bundled), config) {
        return Err("The terminal link cannot be recreated without the app's setup consent and a missing link".into());
    }
    link::create(home, bundled, false)
}

// Inspect the loaded job, not a plist that may have changed since launchd loaded it.
fn loaded_job_matches(text: &str, binary: &Path, home: &Path, port: u16, default_home: &Path) -> bool {
    if logic::foreign_owner(
        &logic::launchd_environment(text),
        &default_home.to_string_lossy(),
        home,
        port,
    )
    .is_some()
    {
        return false;
    }
    let mut lines = text.lines().skip_while(|line| *line != "\targuments = {");
    lines.next();
    let Some(argument) = lines.next().map(str::trim).filter(|line| line.starts_with('/')) else {
        return false;
    };
    // Never treat two unresolved paths as proof of ownership.
    match (std::fs::canonicalize(argument), std::fs::canonicalize(binary)) {
        (Ok(job), Ok(cli)) => job == cli,
        _ => false,
    }
}

fn write_consent(config: &Path, path: bool, keep: bool) -> Result<(), String> {
    use std::fs::{self, DirBuilder, OpenOptions};
    use std::io::Write;
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(config)
        .map_err(|e| e.to_string())?;
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let now = std::time::SystemTime::now();
    let temp = config.join(format!(
        ".consent-{}-{}-{}.tmp",
        std::process::id(),
        now.duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temp)
        .map_err(|e| e.to_string())?;
    let record = serde_json::json!({ "at": plist::Date::from(now).to_xml_format(), "path": path, "keep": keep });
    let result = (|| {
        file.write_all(record.to_string().as_bytes())?;
        file.sync_all()?;
        fs::rename(&temp, config.join("consent.json"))
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result.map_err(|e: std::io::Error| e.to_string())
}

#[derive(Debug)]
enum SetupError {
    Existing(String),
    Failed(String),
}

fn required_home(home: Option<&std::ffi::OsStr>) -> Result<PathBuf, String> {
    home.filter(|home| !home.is_empty())
        .map(PathBuf::from)
        .ok_or_else(|| "HOME is not set".into())
}

fn remembered_service_version(config_dir: &Path) -> Option<String> {
    let contents = std::fs::read(config_dir.join("service-version.json")).ok()?;
    let value: Value = serde_json::from_slice(&contents).ok()?;
    value.get("version").and_then(Value::as_str).map(str::to_owned)
}

fn remember_service_version(config_dir: &Path, version: &str) -> Result<(), String> {
    use std::fs::{DirBuilder, OpenOptions};
    use std::io::Write;
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(config_dir)
        .map_err(|error| error.to_string())?;
    let contents = serde_json::to_vec(&serde_json::json!({"version": version}))
        .map_err(|error| error.to_string())?;
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let temp = config_dir.join(format!(
        ".pacer-service-version-{}-{}-{}.tmp",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos(),
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temp)
        .map_err(|error| error.to_string())?;
    let result = (|| {
        file.write_all(&contents)?;
        file.sync_all()?;
        std::fs::rename(&temp, config_dir.join("service-version.json"))
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    result.map_err(|error: std::io::Error| error.to_string())
}

fn editable_rc(home: &Path, shell: &str) -> Option<PathBuf> {
    let rc = profile::rc_file(home, shell)?;
    match std::fs::symlink_metadata(&rc) {
        Ok(metadata) => (metadata.is_file()
            && !metadata.permissions().readonly()
            && std::fs::OpenOptions::new().write(true).open(&rc).is_ok())
        .then_some(rc),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Some(rc),
        Err(_) => None,
    }
}

fn setup_consent_records(
    pacer_home: &Path,
    bundled: &Path,
    config: &Path,
    rc: Option<&Path>,
    clear_keep_mine: bool,
) -> Result<(), SetupError> {
    if let Some(rc) = rc {
        if let profile::EditOutcome::Skipped(reason) = profile::apply(rc) {
            return Err(SetupError::Failed(format!(
                "Could not add pacer to PATH: {} is {reason}",
                rc.display()
            )));
        }
    }
    if clear_keep_mine {
        match std::fs::remove_file(config.join("cli-choice.json")) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(SetupError::Failed(error.to_string())),
        }
    }
    write_consent(config, rc.is_some(), false).map_err(SetupError::Failed)?;
    // ADR 0021: the Welcome/Consent screen's consent is the authorization; record the
    // desktop as owner unconditionally (never for "Keep mine", which never reaches here).
    // The pacer home is passed in, never re-read from the environment: tests run with a temp
    // `home` and must not write the user's real owner record.
    crate::owner::claim_desktop_ownership(pacer_home, bundled, std::time::SystemTime::now()).map_err(SetupError::Failed)
}

fn setup_files(
    home: &Path,
    pacer_home: &Path,
    bundled: &Path,
    config: &Path,
    rc: Option<&Path>,
    replace: bool,
) -> Result<(), SetupError> {
    if replace {
        // UseApp: another terminal command is kept as a `pacer.pre-app-*` backup (ADR 0036).
        link::take_over_terminal(home, bundled, std::time::SystemTime::now()).map_err(SetupError::Failed)?;
    } else {
        link::create(home, bundled, false).map_err(SetupError::Existing)?;
    }
    setup_consent_records(pacer_home, bundled, config, rc, replace)
}

pub struct Cli {
    pub binary: PathBuf,
    pub path: String,
    pub pacer_home: PathBuf,
}
impl Cli {
    pub async fn login_path() -> String {
        let shell = std::env::var("SHELL").unwrap_or_else(|_| {
            if cfg!(target_os = "macos") {
                "/bin/zsh"
            } else {
                "/bin/sh"
            }
            .into()
        });
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let begin = format!("__PACER_PATH_BEGIN_{}_{nonce}__", std::process::id());
        let end = format!("__PACER_PATH_END_{}_{nonce}__", std::process::id());
        let script = format!("printf '%s%s%s' '{begin}' \"$PATH\" '{end}'");
        let mut command = Command::new(shell);
        command.args(["-l", "-c", &script]).kill_on_drop(true);
        tokio::time::timeout(Duration::from_secs(5), command.output())
            .await
            .ok()
            .and_then(Result::ok)
            .filter(|o| o.status.success())
            .and_then(|o| String::from_utf8(o.stdout).ok())
            .and_then(|output| logic::shell_path(&output, &begin, &end).map(str::to_owned))
            .unwrap_or_else(|| std::env::var("PATH").unwrap_or_default())
    }
    pub fn find(
        path: &str,
        bundled: Option<&Path>,
        external: Option<&Path>,
        consented: bool,
        keep: bool,
        remembered: bool,
    ) -> Option<Self> {
        let explicit = std::env::var_os("PACER_BIN")
            .map(PathBuf::from)
            .filter(|p| executable(p));
        let (binary, _) = logic::cli_choice(
            explicit.as_deref(),
            bundled,
            external,
            consented,
            keep,
            remembered,
        );
        Self::at(binary?, path)
    }
    fn at(binary: PathBuf, path: &str) -> Option<Self> {
        // GUI launches lack a useful PATH; keep the discovered CLI's directory available too.
        let system_path = if cfg!(target_os = "macos") {
            "/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin"
        } else {
            "/usr/local/bin:/usr/bin:/bin"
        };
        let path = format!("{}:{path}:{system_path}", binary.parent()?.display());
        let pacer_home = pacer_home();
        Some(Self {
            binary,
            path,
            pacer_home,
        })
    }
    pub async fn run(&self, args: &[&str]) -> Result<String, String> {
        let mut command = Command::new(&self.binary);
        required_home(std::env::var_os("HOME").as_deref())?;
        command
            .args(args)
            .env("PATH", &self.path)
            .env("PACER_HOME", &self.pacer_home)
            .kill_on_drop(true);
        if let Some(binary) = install_binary(bundled_binary().as_deref(), &self.binary) {
            command.env("PACER_BIN", binary);
        }
        let out = tokio::time::timeout(Duration::from_secs(45), command.output())
            .await
            .map_err(|_| "CLI timed out")?
            .map_err(|_| "Unable to run pacer")?;
        if !out.status.success() {
            return Err(format!("pacer {} failed ({})", args.join(" "), out.status));
        }
        String::from_utf8(out.stdout).map_err(|_| "Invalid CLI output".into())
    }
    pub async fn run_timeout(&self, args: &[&str], timeout: Duration) -> Result<String, String> {
        let mut command = Command::new(&self.binary);
        required_home(std::env::var_os("HOME").as_deref())?;
        command
            .args(args)
            .env("PATH", &self.path)
            .env("PACER_HOME", &self.pacer_home)
            .kill_on_drop(true);
        if let Some(binary) = install_binary(bundled_binary().as_deref(), &self.binary) {
            command.env("PACER_BIN", binary);
        }
        let out = tokio::time::timeout(timeout, command.output())
            .await
            .map_err(|_| "CLI timed out")?
            .map_err(|_| "Unable to run pacer")?;
        if !out.status.success() {
            // The CLI's own reason (for example EACCES): its last error line, redacted
            // (`logic::cli_error_tail`).
            let home = std::env::var("HOME").ok();
            return Err(match logic::cli_error_tail(&out.stderr, home.as_deref()) {
                Some(tail) => format!("pacer {} failed ({}): {tail}", args.join(" "), out.status),
                None => format!("pacer {} failed ({})", args.join(" "), out.status),
            });
        }
        String::from_utf8(out.stdout).map_err(|_| "Invalid CLI output".into())
    }
    pub async fn auth(&self) -> Result<Url, String> {
        logic::auth_url(&self.run(&["open", "--print"]).await?)
    }
}

#[derive(Clone)]
pub struct Session {
    pub client: Client,
    pub origin: String,
    service_version: Option<String>,
    hello_identity: std::sync::Arc<std::sync::Mutex<Value>>,
    /// Origin + owner + hello fields that identify the signed-in service for reuse probes.
    reuse_fingerprint: std::sync::Arc<std::sync::Mutex<Value>>,
    owner_identity: String,
    /// Last `client.register` id; reused across transient reconnects until the service forgets it.
    client_id: Option<String>,
    /// Capture-worker credential from register / claim rotation; resume must pass it so the
    /// desktop capture observer restarts after a reused session.
    capture_token: std::sync::Arc<std::sync::Mutex<Option<String>>>,
    pub cookies: std::sync::Arc<reqwest::cookie::Jar>,
    pub ops: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
}
async fn count_active_tasks(session: &Session) -> Option<usize> {
    let mut count = 0usize;
    let mut before: Option<String> = None;
    let mut seen = std::collections::HashSet::new();
    for _ in 0..100 {
        let mut params = serde_json::json!({"states":["running","queued"],"limit":200});
        if let Some(cursor) = &before { params["before"] = serde_json::json!(cursor); }
        let page = session.op("task.list", &params).await.ok()?;
        count = count.checked_add(page["tasks"].as_array()?.len())?;
        let Some(next) = page["next"].as_str() else { return Some(count) };
        if !seen.insert(next.to_owned()) { return None }
        before = Some(next.to_owned());
    }
    None
}
impl Session {
    pub fn service_version(&self) -> Option<&str> { self.service_version.as_deref() }
    #[cfg(test)]
    pub(crate) fn for_capture_test(client: Client, origin: String) -> Self {
        Self {
            client,
            origin,
            service_version: None,
            cookies: Default::default(),
            ops: Default::default(),
            hello_identity: Default::default(),
            reuse_fingerprint: Default::default(),
            owner_identity: String::new(),
            client_id: None,
            capture_token: Default::default(),
        }
    }
    pub(crate) fn set_capture_token(&self, token: Option<String>) {
        *self.capture_token.lock().unwrap() = token;
    }
    pub(crate) fn capture_token(&self) -> Option<String> {
        self.capture_token.lock().unwrap().clone()
    }
    pub async fn connect(cli: &Cli, auth: &Url) -> Result<Self, String> {
        // Use exactly the home passed to CLI discovery, including PACER_HOME overrides.
        let token = std::fs::read_to_string(cli.pacer_home.join("token"))
            .map_err(|_| "Unable to read service token")?;
        Self::exchange(auth, token).await
    }
    async fn exchange(auth: &Url, token: String) -> Result<Self, String> {
        let origin = logic::local_origin(auth).ok_or("Invalid origin")?;
        let cookies = std::sync::Arc::new(reqwest::cookie::Jar::default());
        let client = Client::builder()
            .cookie_provider(cookies.clone())
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(5))
            .user_agent(concat!("pacer-desktop/", env!("CARGO_PKG_VERSION")))
            .default_headers(native_headers(&origin)?)
            .build()
            .map_err(|_| "Unable to create client")?;
        use sha2::Digest;
        let owner_identity=format!("{:x}",sha2::Sha256::digest(token.trim().as_bytes()));
        let mut session = Self {
            client,
            origin,
            service_version: None,
            hello_identity: Default::default(),
            reuse_fingerprint: Default::default(),
            owner_identity,
            client_id: None,
            capture_token: Default::default(),
            cookies,
            ops: Default::default(),
        };
        if token.trim().is_empty() {
            return Err("Missing service token".into());
        }
        // Bearer authorization belongs exclusively to this request, never to default headers.
        let mut authorization =
            reqwest::header::HeaderValue::from_str(&format!("Bearer {}", token.trim()))
                .map_err(|_| "Invalid service token")?;
        authorization.set_sensitive(true);
        drop(token);
        let response = session
            .client
            .post(format!("{}/v3/session/exchange", session.origin))
            .header(reqwest::header::AUTHORIZATION, authorization)
            .timeout(Duration::from_secs(15))
            .send()
            .await
            .map_err(|e| {
                if e.is_timeout() {
                    "Session exchange timed out"
                } else if e.is_connect() {
                    "Unable to connect to the local service for session exchange"
                } else {
                    "Session exchange request failed"
                }
            })?;
        if response.status() != reqwest::StatusCode::NO_CONTENT {
            return Err(format!(
                "Session exchange failed (HTTP {})",
                response.status().as_u16()
            ));
        }
        let hello = session.json("/v3/hello").await?;
        logic::check_hello(&hello).map_err(str::to_owned)?;
        session.replace_ops(&hello);
        session.service_version = hello["pacer"].as_str().map(str::to_owned);
        Ok(session)
    }
    pub fn replace_ops(&self, hello: &Value) {
        *self.hello_identity.lock().unwrap()=serde_json::json!([hello["instance"],hello["instance_id"],hello["service_id"],hello["service"]["identity"]]);
        *self.reuse_fingerprint.lock().unwrap() =
            session_reuse_fingerprint(&self.origin, &self.owner_identity, hello);
        *self.ops.lock().unwrap() = hello["ops"].as_array().map(|ops|ops.iter().filter_map(|v|v.as_str().map(str::to_owned)).collect()).unwrap_or_default();
    }
    pub async fn op(&self, op: &str, params: &Value) -> Result<Value, String> {
        self.op_timeout(op, params, Duration::from_secs(10)).await
    }
    /// Same as `op`, with a caller-chosen request timeout. The heartbeat uses this to give
    /// itself more headroom than a user-triggered op should ever need to wait.
    pub async fn op_timeout(&self, op: &str, params: &Value, timeout: Duration) -> Result<Value, String> {
        if crate::actions::dispatch(&serde_json::json!({"op":op,"params":params})).is_none()
            || op == "ui.open"
        {
            return Err("Invalid operation".into());
        }
        self.client
            .post(format!("{}/v3/ops/{op}", self.origin))
            .header("Origin", &self.origin)
            // Cookie writes must say exactly "app" (the service's CSRF check); reads keep the desktop label.
            .header("X-Pacer-Client", "app")
            .json(params)
            .timeout(timeout)
            .send()
            .await
            .map_err(|_| "Operation failed")?
            .error_for_status()
            .map_err(|e| logic::session_error(e.status().map(|status| status.as_u16())))?
            .json::<Value>()
            .await
            .map(|v| v["result"].clone())
            .map_err(|_| "Invalid service response".into())
    }
    pub async fn json(&self, path: &str) -> Result<Value, String> {
        self.client
            .get(format!("{}{path}", self.origin))
            .timeout(Duration::from_secs(15))
            .send()
            .await
            .map_err(|e| {
                if e.is_timeout() {
                    logic::session_end("stopped", format!("{path} timed out"))
                } else {
                    logic::session_error(e.status().map(|status| status.as_u16())).to_owned()
                }
            })?
            .error_for_status()
            .map_err(|e| logic::session_error(e.status().map(|status| status.as_u16())).to_owned())?
            .json()
            .await
            .map_err(|error| {
                if error.is_decode() {
                    if path == "/v3/hello" { "protocol".into() } else { "Invalid service response".into() }
                } else {
                    logic::session_end("stopped", format!("{path} response body timed out or failed"))
                }
            })
    }
}

async fn wait_for_snapshot(app: &AppHandle, session: &Session) -> Result<Value, String> {
    let mut paused = false;
    loop {
        let snapshot = session.json("/v3/snapshot").await?;
        let waiting = logic::volume_waiting(&snapshot);
        *app.state::<Shell>().waiting.lock().unwrap() = waiting.clone();
        if waiting.is_some() || privacy_prompt() {
            if !paused {
                desktop_log!("pacer lifecycle: waiting for OS volume approval; restart suppressed");
            }
            paused = true;
            crate::diagnostic_recovery(app, &logic::diagnosis("permission", waiting));
            tokio::time::sleep(Duration::from_secs(1)).await;
        } else {
            if paused {
                desktop_log!(
                    "pacer lifecycle: OS volume wait cleared; authenticating automatically"
                );
                return Err("sessionExpired".into());
            }
            return Ok(snapshot);
        }
    }
}

/// The user moved the app: the owner record names this app's old place, which is gone.
/// The app takes the record for its own path, so the service keeps following it.
fn reclaim_moved_app(pacer_home: &Path) {
    let Some(bundled) = bundled_binary() else { return };
    match crate::service_sync::reclaim_moved(
        pacer_home,
        &bundled,
        crate::app_update::location(),
        std::time::SystemTime::now(),
    ) {
        Ok(true) => desktop_log!("pacer lifecycle: the app moved; it owns the installation at its new place"),
        Ok(false) => {}
        Err(error) => desktop_log!("pacer lifecycle: could not record the moved app as the owner: {error}"),
    }
}

/// The installation record names this app's bundled CLI (ADR 0021).
fn recorded_owner(pacer_home: &Path) -> bool {
    bundled_binary().is_some_and(|bundled| crate::service_sync::owns(pacer_home, &bundled))
}

/// This bundle's CLI when the app owns the installation (ADR 0021), else `None`.
fn owned_cli(cli: Option<&Cli>) -> Option<Cli> {
    let cli = cli?;
    let bundled = bundled_binary()?;
    crate::service_sync::owns(&cli.pacer_home, &bundled).then(|| Cli {
        binary: bundled,
        path: cli.path.clone(),
        pacer_home: cli.pacer_home.clone(),
    })
}

/// The installation's `update_channel` as the bundled CLI prints it. The command reads
/// the strategy itself, so it answers while the service is down; it fails on a missing
/// or invalid strategy, and the caller then reads the file's own line.
pub(crate) async fn read_update_channel_setting() -> Option<String> {
    let cli = Cli {
        binary: bundled_binary()?,
        path: std::env::var("PATH").unwrap_or_default(),
        pacer_home: pacer_home(),
    };
    match cli
        .run_timeout(&["config", "get", "update_channel", "--json"], Duration::from_secs(10))
        .await
    {
        Ok(reply) => Some(reply),
        Err(error) => {
            desktop_log!("pacer update: could not read update_channel ({error}); reading the strategy file");
            None
        }
    }
}

/// Asks the owned service to pause running work before this app replaces itself or its
/// service (ADR 0034). Bounded: the update or install proceeds whether or not this
/// succeeds, because the new service resumes any task that should be running and has no
/// live agent.
pub(crate) async fn pause_running_work() {
    let home = pacer_home();
    let Some(bundled) = bundled_binary() else { return };
    if !crate::service_sync::owns(&home, &bundled) {
        // An attached service is not restarted by this update; its work keeps running.
        return;
    }
    let cli = Cli { binary: bundled, path: std::env::var("PATH").unwrap_or_default(), pacer_home: home };
    match cli
        .run_timeout(&["api", "call", "work.pause", "--json"], Duration::from_secs(15))
        .await
    {
        Ok(reply) => desktop_log!("pacer update: paused running work: {}", reply.trim()),
        Err(error) => desktop_log!("pacer update: could not pause running work ({error}); updating anyway"),
    }
}

/// The install did not happen, so no new service will start: tell this one to resume the
/// work it paused. Without this the service waits out its pause deadline first.
pub(crate) async fn resume_paused_work() {
    let home = pacer_home();
    let Some(bundled) = bundled_binary() else { return };
    if !crate::service_sync::owns(&home, &bundled) {
        return;
    }
    let cli = Cli { binary: bundled, path: std::env::var("PATH").unwrap_or_default(), pacer_home: home };
    match cli
        .run_timeout(&["api", "call", "work.resume", "--json"], Duration::from_secs(15))
        .await
    {
        Ok(reply) => desktop_log!("pacer update: resumed paused work: {}", reply.trim()),
        Err(error) => desktop_log!("pacer update: could not resume paused work ({error}); the service resumes it when its pause expires"),
    }
}

/// Unloads the old updater's recovery jobs and deletes its transaction folders and
/// records, and the same for the old service takeover (ADR 0036: without the helper no
/// takeover can be in flight). Only a journal's `state` is read, to leave an update that may
/// still be running alone (`service_sync::unfinished_installations`). Returns whether such a
/// transaction was left, so the caller tries again later.
pub(crate) async fn clear_old_updater_leftovers(pacer_home: &Path) -> bool {
    // Installations whose recovery job did not unload: their folder and job file stay, so
    // the next launch derives the job's label again and retries.
    #[allow(unused_mut)]
    let mut keep: Vec<String> = Vec::new();
    #[allow(unused_mut)]
    let mut in_flight: Vec<String> = Vec::new();
    // A takeover recovery job that did not unload keeps its folder until the next launch.
    #[allow(unused_mut)]
    let mut takeover_kept = false;
    #[cfg(target_os = "macos")]
    {
        extern "C" {
            fn getuid() -> u32;
        }
        let uid = unsafe { getuid() };
        // A fixture build may only touch the one recovery label its lease reserves.
        #[cfg(feature = "ota-fixture")]
        let fixture_label = pacer_desktop::build_config::fixture_policy().map(|policy| policy.recovery_label);
        #[cfg(feature = "ota-fixture")]
        let prefixes: Vec<&str> = fixture_label.iter().map(String::as_str).collect();
        // Only this installation's jobs: the ids of the folders about to be deleted.
        #[cfg(not(feature = "ota-fixture"))]
        let owned = crate::service_sync::recovery_prefixes(pacer_home);
        #[cfg(not(feature = "ota-fixture"))]
        let prefixes: Vec<&str> = owned.iter().map(String::as_str).collect();
        let listed = manager_output("/bin/launchctl", &["list".into()]).await;
        if listed.is_err() {
            // Unknown whether any job is loaded: delete nothing it could be found by.
            desktop_log!("pacer lifecycle: could not list launchd jobs; old update state stays until the next launch");
            return false;
        }
        if let Ok(output) = listed {
            let listing = String::from_utf8_lossy(&output.stdout);
            in_flight = crate::service_sync::unfinished_installations(pacer_home, std::time::SystemTime::now());
            keep.extend(in_flight.iter().cloned());
            for label in crate::service_sync::recovery_labels(&listing, &prefixes) {
                if crate::service_sync::label_installation(&label).is_some_and(|id| in_flight.iter().any(|kept| kept == id)) {
                    continue;
                }
                let target = format!("gui/{uid}/{label}");
                let gone = manager_output("/bin/launchctl", &["bootout".into(), target]).await;
                let gone = gone.is_ok_and(|output| output.status.success());
                desktop_log!("pacer lifecycle: removed old update recovery job {label}: {gone}");
                if !gone {
                    if let Some(id) = crate::service_sync::label_installation(&label) {
                        keep.push(id.to_owned());
                    }
                }
            }
            // A fixture lease shares its one recovery label, already handled above.
            #[cfg(feature = "ota-fixture")]
            let takeover_labels: Vec<String> = Vec::new();
            #[cfg(not(feature = "ota-fixture"))]
            let takeover_labels = crate::service_sync::takeover_labels(pacer_home);
            for label in crate::service_sync::loaded_labels(&listing, &takeover_labels) {
                let target = format!("gui/{uid}/{label}");
                let gone = manager_output("/bin/launchctl", &["bootout".into(), target]).await;
                let gone = gone.is_ok_and(|output| output.status.success());
                desktop_log!("pacer lifecycle: removed old takeover recovery job {label}: {gone}");
                takeover_kept |= !gone;
            }
            if let Some(home) = std::env::var_os("HOME").filter(|_| !takeover_kept) {
                let agents = PathBuf::from(home).join("Library/LaunchAgents");
                for label in &takeover_labels {
                    let plist = agents.join(format!("{label}.plist"));
                    if std::fs::symlink_metadata(&plist).is_ok() {
                        let _ = crate::service_sync::remove(&plist);
                    }
                }
            }
        }
        if let Some(home) = std::env::var_os("HOME") {
            let agents = PathBuf::from(home).join("Library/LaunchAgents");
            let plists = crate::service_sync::recovery_plists(&agents, &prefixes);
            for path in crate::service_sync::without_installations(plists, &keep) {
                let _ = crate::service_sync::remove(&path);
            }
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        in_flight = crate::service_sync::unfinished_installations(pacer_home, std::time::SystemTime::now());
        keep.extend(in_flight.iter().cloned());
    }
    if !in_flight.is_empty() {
        desktop_log!("pacer lifecycle: an old update transaction may still be running; its files stay for now");
    }
    let mut leftovers = crate::service_sync::without_installations(crate::service_sync::leftover_paths(pacer_home), &keep);
    let takeover = crate::service_sync::takeover_dir(pacer_home);
    if !takeover_kept && std::fs::symlink_metadata(&takeover).is_ok() {
        leftovers.push(takeover);
    }
    for path in leftovers {
        match crate::service_sync::remove(&path) {
            Ok(()) => desktop_log!("pacer lifecycle: removed old update state {}", path.display()),
            Err(error) => desktop_log!("pacer lifecycle: could not remove old update state: {error}"),
        }
    }
    !in_flight.is_empty()
}

/// The service job runs this bundle's CLI. macOS only: elsewhere the desktop cannot prove it owns the service unit.
#[cfg(target_os = "macos")]
async fn owned_service_restartable(pacer_home: &Path) -> bool {
    owned_service_job(pacer_home).await
}

#[cfg(not(target_os = "macos"))]
async fn owned_service_restartable(_pacer_home: &Path) -> bool {
    false
}

#[cfg(target_os = "macos")]
async fn owned_service_job(home: &Path) -> bool {
    let args = match launchctl_args("print") {
        Ok(args) => args,
        Err(_) => return false,
    };
    let default_home = PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".pacer");
    let Some(output) = manager_output("/bin/launchctl", &args).await.ok() else {
        return false;
    };
    if !output.status.success() {
        return false;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let Some(binary) = bundled_binary() else {
        return false;
    };
    loaded_job_matches(&text, &binary, home, service_port(), &default_home)
}

async fn connected(app: &AppHandle, cli: &Cli, first_run: &mut FirstRun) -> Result<(), String> {
    desktop_log!("pacer lifecycle: requesting desktop sign-in link");
    let web_auth = cli.auth().await?;
    desktop_log!("pacer lifecycle: exchanging local service session");
    let session = Session::connect(cli, &web_auth).await?;
    first_run.signed_in = true;
    // Manual installs: hand running work to a newer owned service once.
    let (job_state, _) = job_state(&cli.pacer_home, service_port()).await;
    let attached = matches!(job_state, logic::JobState::Foreign);
    let config_dir = app.path().app_config_dir().ok();
    let remembered = config_dir.as_ref().and_then(|dir| remembered_service_version(dir));
    let decision = logic::handover_decision(
        remembered.as_deref(),
        session.service_version().unwrap_or(""),
        attached,
    );
    match decision {
        logic::HandoverDecision::Call => {
            let new_version = session.service_version().unwrap_or("").to_owned();
            // A takeover onto a service of the app's own version restarted it; it did not update it.
            let restarted = app.state::<Shell>().took_over.swap(false, Ordering::SeqCst)
                && new_version == env!("CARGO_PKG_VERSION");
            let session = session.clone();
            let config_dir = config_dir.clone();
            tokio::spawn(async move {
                match session
                    .op_timeout("service.handover", &serde_json::json!({"wait_s": 60}), Duration::from_secs(75))
                    .await
                {
                    Ok(summary) => {
                        desktop_log!("pacer lifecycle: service handover: {}", logic::handover_log(&summary, restarted));
                        // A deferred reply settles nothing: keep the old version so the next
                        // connect calls again.
                        if logic::handover_reply_settled(&summary) {
                            if let Some(config_dir) = config_dir.as_ref() {
                                let _ = remember_service_version(config_dir, &new_version);
                            }
                        }
                    }
                    Err(error) => {
                        desktop_log!("pacer lifecycle: service handover failed: {}", error);
                    }
                }
            });
        }
        logic::HandoverDecision::StoreOnly => {
            if let (Some(config_dir), Some(version)) = (config_dir.as_ref(), session.service_version()) {
                let _ = remember_service_version(config_dir, version);
            }
        }
        _ => {}
    }
    // "Use the app's service" (ADR 0036): offered while the app is not the owner and the
    // service runs another executable. Detected on every connection; shown at launch unless
    // the user kept their own command or said "Not now" for this build.
    if std::env::var_os("PACER_BIN").is_none() && !attached {
        match (detect_takeover(&cli.pacer_home).await, app.path().app_config_dir().ok()) {
            (Some(candidate), Some(config)) => {
                let (task_count, terminal_count) = count_session_work(&session).await;
                let mut inspection = serde_json::json!({
                    "currentPath": candidate.program,
                    "replacementPath": bundled_binary(),
                    "label": candidate.label,
                    "port": candidate.port,
                    "dataHome": candidate.home,
                });
                logic::refresh_takeover_work(&mut inspection, session.service_version(), task_count, terminal_count);
                let dismissed = logic::takeover_dismissed(&config, &candidate.sha256);
                let (_, keep) = consent_choice(&config);
                *app.state::<Shell>().takeover.lock().unwrap() = Some(crate::TakeoverView { candidate, inspection });
                let reviewing = app
                    .state::<Shell>()
                    .diagnosis
                    .lock()
                    .unwrap()
                    .as_ref()
                    .is_some_and(|d| d.page == "takeover");
                // An offer the user is reviewing stays until they choose.
                if reviewing || logic::launch_offer(keep, dismissed) {
                    crate::recovery(app, "takeover");
                    return Err("takeover".into());
                }
            }
            _ => *app.state::<Shell>().takeover.lock().unwrap() = None,
        }
    }
    // An owned service on another version, or registered to another executable, is
    // registered to the bundled binary once per (service version, app version) pair per
    // launch, so the existing step-0 handover/remember logic can run after reconnect.
    let service_version = session.service_version().unwrap_or("").to_owned();
    let app_version = env!("CARGO_PKG_VERSION").to_owned();
    let already_attempted = app
        .state::<Shell>()
        .service_restart_attempted_pairs
        .lock()
        .unwrap()
        .contains(&(service_version.clone(), app_version.clone()));
    let (restart_decision, elsewhere) =
        owned_restart_decision(cli, session.service_version.as_deref(), job_state, already_attempted).await;
    let held = app.state::<Shell>().owned_install.lock().unwrap().holds(std::time::Instant::now());
    match logic::owned_install_gate(restart_decision, held) {
        logic::OwnedInstallGate::Install => {
            app.state::<Shell>()
                .service_restart_attempted_pairs
                .lock()
                .unwrap()
                .insert((service_version.clone(), app_version.clone()));
            desktop_log!(
                "pacer lifecycle: registering the owned service {} (registered elsewhere: {elsewhere}) to app {}",
                service_version,
                app_version
            );
            return Err("owned-service-restart-ready".into());
        }
        // The last install failed: keep using this service until its wait ends.
        logic::OwnedInstallGate::Wait => {}
        logic::OwnedInstallGate::Nothing => {
            // Converged some other way (a lifecycle install, a fix from a terminal): no failure
            // to show. Only decided again while a failure is on record.
            let (failing, reinstall) = {
                let shell = app.state::<Shell>();
                let install = shell.owned_install.lock().unwrap();
                (install.failing(), install.needs_reinstall())
            };
            // Only a reinstall clears that failure (the app restarts after one).
            if failing && !reinstall {
                let (wanted, _) = owned_restart_decision(cli, session.service_version.as_deref(), job_state, false).await;
                if wanted != logic::ServiceRestartDecision::Restart {
                    app.state::<Shell>().owned_install.lock().unwrap().succeeded();
                }
            }
        }
    }
    // While the install that would update an older service is failing, the app keeps using it
    // as if the user chose to (with the older-service title and tray label) and Settings shows
    // the failure, instead of the outdated-service page.
    // The acceptance is derived, not recorded: once the failure clears, the page comes back.
    let failing = app.state::<Shell>().owned_install.lock().unwrap().failing();
    let accepted = app.state::<Shell>().old_service_ack.lock().unwrap().clone().or_else(|| {
        logic::implicit_old_service_ack(failing, env!("CARGO_PKG_VERSION"), session.service_version.as_deref())
    });
    let gate = logic::service_gate(
        env!("CARGO_PKG_VERSION"),
        session.service_version.as_deref(),
        accepted.as_deref(),
    );
    if gate != logic::ServiceGate::Open {
        let page = if gate == logic::ServiceGate::ExplainOlder {
            "outdatedService"
        } else {
            "unverifiedService"
        };
        let mut detail = logic::diagnosis(page, None);
        *app.state::<Shell>().pending_service_key.lock().unwrap() =
            Some(session.service_version.clone().unwrap_or_default());
        detail.installed = Some(logic::display_service_release(
            session.service_version.as_deref(),
        ));
        detail.version = Some(env!("CARGO_PKG_VERSION").into());
        crate::diagnostic_recovery(app, &detail);
        #[cfg(feature = "ota-fixture")]
        if logic::fixture_continue_old_service(
            gate,
            env!("CARGO_PKG_VERSION"),
            session.service_version.as_deref(),
            pacer_desktop::build_config::fixture_policy().is_some_and(|policy| {
                policy.permits_old_service_choice()
                    && std::env::current_exe().ok() == Some(policy.current_app.join("Contents/MacOS/pacer"))
            }),
        ) {
            let queued = logic::queue_fixture_old_service_choice(
                &mut app.state::<Shell>().shell_action.lock().unwrap(),
            );
            app.state::<Shell>().wake.notify_one();
            if queued {
                desktop_log!("pacer lifecycle: fixture old-service choice queued");
            }
        }
        return Err(page.into());
    }
    if matches!(
        logic::service_release(env!("CARGO_PKG_VERSION"), session.service_version.as_deref()),
        logic::ServiceRelease::Matched | logic::ServiceRelease::Newer
    ) {
        *app.state::<Shell>().old_service_ack.lock().unwrap() = None;
        *app.state::<Shell>().pending_service_key.lock().unwrap() = None;
    }

    let snapshot = wait_for_snapshot(app, &session).await?;
    if snapshot["service"]["starting"] == true
        || snapshot["snapshot"]["service"]["starting"] == true
    {
        return Err("starting".into());
    }
    crate::approvals::refresh_notifications();
    let registration = session
        .op(
            "client.register",
            &registration_params(
                crate::approvals::notifications_presentable(),
                crate::approvals::notification_permission_reported(),
                crate::approvals::notification_alerts_state(),
            ),
        )
        .await?;
    let client_id = registration["client_id"]
        .as_str()
        .ok_or("Missing client id")?
        .to_owned();
    reconcile_cursor(app,&session,&cli.pacer_home,&snapshot).await?;
    if logic::local_origin(&web_auth).as_deref() != Some(&session.origin) {
        return Err(logic::session_end("stopped", "service origin changed"));
    }
    let mut session = session;
    session.client_id = Some(client_id.clone());
    let capture_token = registration["capture_worker"].as_str().map(str::to_owned);
    session.set_capture_token(capture_token.clone());
    *app.state::<Shell>().session.lock().unwrap() = Some(session.clone());
    crate::activate(app, &session.origin, web_auth)?;
    crate::update_tray_snapshot(app, &snapshot);
    keep_session_alive(app, cli, &session, &client_id, capture_token, None).await
}
/// Fingerprint compared on reuse probes. Includes owner and hello fields that exist on today's
/// service (`pacer` / `coreBuild` / optional instance keys), not only the cursor hello_identity.
fn session_reuse_fingerprint(origin: &str, owner: &str, hello: &Value) -> Value {
    serde_json::json!([
        origin,
        owner,
        hello.get("pacer"),
        hello.get("protocol"),
        hello.get("coreBuild"),
        hello.get("instance"),
        hello.get("instance_id"),
        hello.get("service_id"),
        hello.pointer("/service/identity"),
    ])
}
/// Cheap `/v3/hello` probe with existing cookies: same identity, changed, expired, or transient miss.
async fn classify_session_reuse_probe(session: &Session) -> Result<logic::SessionReuseProbe, String> {
    match session.json("/v3/hello").await {
        Ok(hello) => {
            if let Err(message) = logic::check_hello(&hello).map_err(str::to_owned) {
                return Err(message);
            }
            let expected = session.reuse_fingerprint.lock().unwrap().clone();
            let identity =
                session_reuse_fingerprint(&session.origin, &session.owner_identity, &hello);
            if identity == expected {
                session.replace_ops(&hello);
                Ok(logic::SessionReuseProbe::SameIdentity)
            } else {
                Ok(logic::SessionReuseProbe::IdentityChanged)
            }
        }
        Err(message) if logic::session_end_code(&message) == "sessionExpired" => {
            Ok(logic::SessionReuseProbe::SessionExpired)
        }
        Err(message) if matches!(message.as_str(), "protocol" | "oldApp") => Err(message),
        Err(_) => Ok(logic::SessionReuseProbe::TransientFailure),
    }
}
/// Client id plus optional capture credential after a resume heartbeat or re-register.
struct RegisteredClient {
    client_id: String,
    capture_token: Option<String>,
}
/// Prefer a fresh `capture_worker` from re-register; otherwise keep the session's token.
fn resume_capture_token(prior: Option<String>, registration: Option<&Value>) -> Option<String> {
    registration
        .and_then(|value| value["capture_worker"].as_str())
        .map(str::to_owned)
        .or(prior)
}
/// Reuse the registered client id when the service still knows it; otherwise register again.
/// Register failures return `reuseFailed` so the Connect arm Recover / full-signs-in instead of
/// calling resume again in a tight loop with a still-held session.
async fn ensure_registered_client(
    session: &Session,
    client_id: &str,
) -> Result<RegisteredClient, String> {
    let beat = session
        .op_timeout(
            "client.heartbeat",
            &heartbeat_params(
                client_id,
                crate::approvals::notifications_presentable(),
                crate::approvals::notification_permission_reported(),
                crate::approvals::notification_alerts_state(),
            ),
            HEARTBEAT_OP_TIMEOUT,
        )
        .await;
    match beat {
        Ok(_) => Ok(RegisteredClient {
            client_id: client_id.to_owned(),
            capture_token: resume_capture_token(session.capture_token(), None),
        }),
        Err(message) if logic::session_end_code(&message) == "sessionExpired" => Err(message),
        Err(message) => {
            desktop_log!(
                "pacer lifecycle: client {client_id} not accepted on resume ({message}); re-registering"
            );
            let registration = match session
                .op(
                    "client.register",
                    &registration_params(
                        crate::approvals::notifications_presentable(),
                        crate::approvals::notification_permission_reported(),
                        crate::approvals::notification_alerts_state(),
                    ),
                )
                .await
            {
                Ok(value) => value,
                Err(error) if logic::session_end_code(&error) == "sessionExpired" => {
                    return Err(error);
                }
                Err(error) => {
                    return Err(logic::session_reuse_failed(format!(
                        "client re-register failed: {error}"
                    )));
                }
            };
            let new_id = registration["client_id"].as_str().ok_or_else(|| {
                logic::session_reuse_failed("client re-register failed: Missing client id")
            })?;
            Ok(RegisteredClient {
                client_id: new_id.to_owned(),
                capture_token: resume_capture_token(
                    session.capture_token(),
                    Some(&registration),
                ),
            })
        }
    }
}
/// After a transient end, keep cookies and reopen stream/heartbeat when the service identity matches.
async fn resume_signed_in_session(
    app: &AppHandle,
    cli: &Cli,
    probe_client: &Client,
    first_error: &str,
) -> Result<(), String> {
    let mut end_reason = first_error.to_owned();
    let mut probe_strikes = logic::SessionOpStrikes::default();
    // Consecutive reuse cycles that never open the event stream; reset when connected.
    let mut cycles_without_stream = 0u8;
    loop {
        if !logic::session_reuse_eligible(&end_reason) {
            return Err(end_reason);
        }
        let Some(session) = app.state::<Shell>().session.lock().unwrap().clone() else {
            return Err(end_reason);
        };
        let Some(prior_client_id) = session.client_id.clone() else {
            return Err(logic::session_reuse_failed("no registered client id"));
        };
        desktop_log!(
            "pacer lifecycle: connection ended ({end_reason}); probing signed-in session reuse"
        );
        app.state::<crate::ipc_transport::Bridge>().status(serde_json::json!({
            "type": "status",
            "status": "reconnecting",
            "reason": "session-reuse",
        }));
        let probe = match classify_session_reuse_probe(&session).await {
            Ok(probe) => probe,
            Err(hard) => return Err(hard),
        };
        match logic::session_reuse_decision(&end_reason, probe) {
            logic::SessionReuseDecision::FullSignIn => {
                // Terminal for this resume attempt: must not be reuse-eligible, or the
                // Connect arm would call resume again forever while shell.session is Some.
                return Err(match probe {
                    logic::SessionReuseProbe::SessionExpired => "sessionExpired".into(),
                    logic::SessionReuseProbe::IdentityChanged => {
                        logic::session_reuse_failed("service identity changed")
                    }
                    _ => end_reason,
                });
            }
            logic::SessionReuseDecision::RetryProbe => {
                let outcome: Result<(), String> =
                    Err(logic::session_end("stopped", "session reuse probe failed"));
                if probe_strikes.observe(&outcome) {
                    return Err(logic::session_reuse_failed(format!(
                        "session reuse probe failed after {} attempts",
                        logic::SESSION_OP_STRIKES
                    )));
                }
                tokio::time::sleep(Duration::from_secs(1)).await;
                continue;
            }
            logic::SessionReuseDecision::Reuse => {
                probe_strikes.observe(&Ok(()));
            }
        }
        desktop_log!(
            "pacer lifecycle: reusing signed-in session; reopening event stream (skipping desktop sign-in)"
        );
        let registered = ensure_registered_client(&session, &prior_client_id).await?;
        let client_id = registered.client_id;
        let capture_token = registered.capture_token;
        let mut session = session;
        session.client_id = Some(client_id.clone());
        session.set_capture_token(capture_token.clone());
        *app.state::<Shell>().session.lock().unwrap() = Some(session.clone());
        // Keep the webview on the service origin; only the stream/heartbeat restart.
        app.state::<Shell>().diagnosis.lock().unwrap().take();
        app.state::<Shell>()
            .main_page
            .lock()
            .unwrap()
            .shell_state("connected");
        let reached_connected = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let result = tokio::select! {
            result = keep_session_alive(
                app,
                cli,
                &session,
                &client_id,
                capture_token,
                Some(reached_connected.clone()),
            ) => result,
            result = monitor_health(probe_client) => result,
        };
        let connected = reached_connected.load(std::sync::atomic::Ordering::SeqCst);
        match result {
            Ok(()) => return Ok(()),
            Err(error) => {
                if logic::observe_reuse_cycle_without_stream(&mut cycles_without_stream, connected)
                {
                    return Err(logic::session_reuse_failed(format!(
                        "reused session did not stay connected after {} attempts",
                        logic::SESSION_OP_STRIKES
                    )));
                }
                // Back off between failed reuse cycles so a half-up service is not hammered.
                if !connected {
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
                end_reason = error;
            }
        }
    }
}
/// Listen, heartbeat and related tasks for an already-signed-in session.
async fn keep_session_alive(
    app: &AppHandle,
    cli: &Cli,
    session: &Session,
    client_id: &str,
    capture_token: Option<String>,
    reached_connected: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
) -> Result<(), String> {
    let shell = app.state::<Shell>();
    tokio::select! {
        result = listen(app, session, client_id, &cli.pacer_home, reached_connected) => result,
        result = heartbeat(app, session, client_id) => result,
        result = watch_owned_install_retry(app, cli, session) => result,
        _ = async {
            if let Some(token) = capture_token.as_deref() {
                if crate::capture::worker(app, session, client_id, token).await.is_err() {
                    desktop_log!("Desktop capture observer disconnected; normal service session remains active");
                }
            }
            std::future::pending::<()>().await;
        } => unreachable!(),
        _ = shell.expired.notified() => Err(if shell.diagnosis.lock().unwrap().as_ref().is_some_and(|d| d.page == "takeover") { "takeover" } else { "sessionExpired" }.into()),
    }
}
async fn monitor_health(client: &Client) -> Result<(), String> {
    let mut strikes = logic::HealthStrikes::default();
    loop {
        tokio::time::sleep(Duration::from_secs(1)).await;
        let probe = health(client, true).await;
        if strikes.observe(probe) {
            return Err("diagnose".into());
        }
    }
}
/// Longer than the shared `op()` timeout: the core's own event loop can block for a couple of
/// seconds under load (background timers), and a heartbeat should outlast that before it even
/// counts as a miss, independent of the retry tolerance below.
const HEARTBEAT_OP_TIMEOUT: Duration = Duration::from_secs(20);
fn registration_params(notifier: bool, notification_permission: Option<String>, notification_alerts: String) -> Value {
    let mut value = serde_json::json!({"kind":"desktop","version":env!("CARGO_PKG_VERSION"),"notifier":notifier,"capture":true,"notification_alerts":notification_alerts});
    if let Some(permission) = notification_permission {
        value["notification_permission"] = permission.into();
    }
    value
}
/// Services before the heartbeat `notifier` flag ignore it, keeping the registered value.
fn heartbeat_params(client_id: &str, notifier: bool, notification_permission: Option<String>, notification_alerts: String) -> Value {
    let mut value = serde_json::json!({"client_id":client_id,"notifier":notifier,"notification_alerts":notification_alerts});
    if let Some(permission) = notification_permission {
        value["notification_permission"] = permission.into();
    }
    value
}
async fn heartbeat(app: &AppHandle, session: &Session, client_id: &str) -> Result<(), String> {
    let mut missing_reported = false;
    let mut interval = tokio::time::interval(Duration::from_secs(30));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    // One slow or failed heartbeat must not tear down the whole session: a core stall can miss
    // a single 30s beat without the connection actually being down. A `sessionExpired` (401)
    // still ends it immediately.
    let mut strikes = logic::SessionOpStrikes::default();
    loop {
        // A permission change beats at once so notifications do not wait out the interval.
        tokio::select! {
            _ = interval.tick() => {}
            _ = crate::approvals::notifications_changed() => {}
        }
        if !missing_reported {
            if let (Ok(home), Ok(config)) = (
                required_home(std::env::var_os("HOME").as_deref()),
                app.path().app_config_dir(),
            ) {
                if missing_link(&home, bundled_binary().as_deref(), &config) {
                    desktop_log!("pacer lifecycle: terminal command was removed; keeping the signed-in service connected");
                    missing_reported = true;
                }
            }
        }

        // A changed answer arrives asynchronously and wakes the loop for another beat.
        crate::approvals::refresh_notifications();
        let result = session
            .op_timeout(
                "client.heartbeat",
                &heartbeat_params(
                    client_id,
                    crate::approvals::notifications_presentable(),
                    crate::approvals::notification_permission_reported(),
                    crate::approvals::notification_alerts_state(),
                ),
                HEARTBEAT_OP_TIMEOUT,
            )
            .await;
        let outcome = result.as_ref().map(|_| ()).map_err(Clone::clone);
        if strikes.observe(&outcome) {
            return match outcome {
                Ok(()) => Ok(()),
                Err(message) => {
                    let ended = logic::heartbeat_terminal_error(message);
                    desktop_log!(
                        "pacer lifecycle: heartbeat ending the session after repeated failures: {ended}"
                    );
                    Err(ended)
                }
            };
        }
    }
}
fn native_headers(origin: &str) -> Result<reqwest::header::HeaderMap,String> {
    let mut headers=crate::ipc_transport::app_headers(origin,"validate")?;
    headers.remove("x-pacer-client-instance");
    headers.insert("x-pacer-client",reqwest::header::HeaderValue::from_static(concat!("desktop/",env!("CARGO_PKG_VERSION"))));
    Ok(headers)
}
fn event_identity(origin: &str, home: &Path, owner: &str, process: &Value, registration: &Value, hello: &Value) -> String {
    serde_json::json!([origin,home,owner,process,registration,hello]).to_string()
}
async fn reconcile_cursor(app: &AppHandle, session: &Session, home: &std::path::Path, snapshot: &Value) -> Result<u64,String> {
    let health=session.json("/health").await?;
    // A process restart is not a new store. Bind to the owner token and service
    // image/registration; PID and birth time alone must not discard replay.
    let process=health["pid"].as_u64().and_then(|pid|u32::try_from(pid).ok())
        .and_then(logic::process_executable)
        .map(|executable|serde_json::json!([executable])).unwrap_or(Value::Null);
    let registration=loaded_program(home,service_port()).await
        .and_then(|program|program_digest(&program).map(|digest|serde_json::json!([digest,program])))
        .unwrap_or(Value::Null);
    let identity=event_identity(&session.origin,home,&session.owner_identity,&process,&registration,&session.hello_identity.lock().unwrap());
    Ok(app.state::<crate::ipc_transport::Bridge>().reconcile_cursor(identity,snapshot["seq"].as_u64().unwrap_or(0)))
}
/// Whether a `control` entity event is addressed to this client: the recipient
/// list includes `client_id`, or a bare `client_id` matches when no list is given.
fn control_targets_client(value: &Value, client_id: &str) -> bool {
    let recipients = value.get("recipients").and_then(|v| v.as_array());
    recipients
        .map(|list| list.iter().any(|item| item.as_str() == Some(client_id)))
        .unwrap_or_else(|| value.get("client_id").and_then(|v| v.as_str()) == Some(client_id))
}

/// Observe one listen-path outcome. On sustained failure (or an expired session), return the
/// ending error; otherwise sleep briefly and let the caller retry without tearing the session down.
async fn listen_strike(
    strikes: &mut logic::SessionOpStrikes,
    outcome: Result<(), String>,
    detail: &str,
) -> Result<(), String> {
    if !strikes.observe(&outcome) {
        tokio::time::sleep(Duration::from_secs(1)).await;
        return Ok(());
    }
    match outcome {
        Ok(()) => Ok(()),
        Err(message) if logic::session_end_code(&message) == "sessionExpired" => Err(message),
        Err(message) if logic::session_end_code(&message) == "stopped" => {
            Err(if message.contains(": ") {
                message
            } else {
                logic::session_end("stopped", detail)
            })
        }
        Err(message) => Err(logic::session_end("stopped", format!("{detail}: {message}"))),
    }
}

async fn listen(
    app: &AppHandle,
    session: &Session,
    client_id: &str,
    home: &std::path::Path,
    reached_connected: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
) -> Result<(), String> {
    // Exactly one owner of the native stream. Reconnect sequentially, never from window callbacks.
    // Hello, snapshot, stream-open and non-SSE replies can each miss once under load; only a
    // sustained streak (or sessionExpired) ends the signed-in session.
    let mut session_strikes = logic::SessionOpStrikes::default();
    loop {
        let hello = match session.json("/v3/hello").await {
            Ok(hello) => {
                session_strikes.observe(&Ok(()));
                hello
            }
            Err(message) if matches!(message.as_str(), "protocol" | "oldApp") => {
                return Err(message);
            }
            Err(message) => {
                listen_strike(
                    &mut session_strikes,
                    Err(message),
                    "hello while listening timed out",
                )
                .await?;
                continue;
            }
        };
        if let Err(message) = logic::check_hello(&hello).map_err(str::to_owned) {
            // Protocol / old-app answers are not transient stalls.
            return Err(message);
        }
        session.replace_ops(&hello);
        let snapshot = match wait_for_snapshot(app, session).await {
            Ok(snapshot) => {
                session_strikes.observe(&Ok(()));
                snapshot
            }
            Err(message) => {
                listen_strike(
                    &mut session_strikes,
                    Err(message),
                    "snapshot while listening timed out",
                )
                .await?;
                continue;
            }
        };
        let mut seq = match reconcile_cursor(app, session, home, &snapshot).await {
            Ok(seq) => {
                session_strikes.observe(&Ok(()));
                seq
            }
            Err(message) => {
                listen_strike(
                    &mut session_strikes,
                    Err(message),
                    "cursor reconcile while listening timed out",
                )
                .await?;
                continue;
            }
        };
        // Opening the event stream can race the same core stalls as the heartbeat. A single
        // slow or failed attempt reconnects the stream, not the whole session (which would
        // force a full re-sign-in); only a sustained failure -- or an expired session, which
        // ends it at once -- gives up and propagates out of listen().
        let mut open_strikes = logic::SessionOpStrikes::default();
        let response = loop {
            // Header construction is a local, deterministic failure (never a stall): build it
            // outside the retried attempt so it still ends the session at once, as before.
            let headers = match app.state::<crate::ipc_transport::Bridge>().instance() {
                Some(instance)=>crate::ipc_transport::app_headers(&session.origin,&instance)?,
                None=>native_headers(&session.origin)?,
            };
            let attempt: Result<reqwest::Response, String> = async {
                tokio::time::timeout(
                    Duration::from_secs(15),
                    session
                        .client
                        .get(format!("{}/v3/events?since={seq}", session.origin))
                        .headers(headers)
                        .header("Accept", "text/event-stream")
                        .send(),
                )
                .await
                .map_err(|_| logic::session_end("stopped", "event stream open timed out"))?
                .map_err(|e| logic::session_error(e.status().map(|status| status.as_u16())).to_string())?
                .error_for_status()
                .map_err(|e| logic::session_error(e.status().map(|status| status.as_u16())).to_string())
            }
            .await;
            match attempt {
                Ok(response) => {
                    if response
                        .headers()
                        .get("content-type")
                        .and_then(|v| v.to_str().ok())
                        .is_some_and(|v| v.starts_with("text/event-stream"))
                    {
                        open_strikes.observe(&Ok(()));
                        break response;
                    }
                    let message = logic::session_end(
                        "stopped",
                        "event stream returned non-SSE content type",
                    );
                    let outcome: Result<(), String> = Err(message.clone());
                    if open_strikes.observe(&outcome) {
                        return Err(logic::session_end(
                            "stopped",
                            format!(
                                "event stream open failed after {} attempts (non-SSE content type)",
                                logic::SESSION_OP_STRIKES
                            ),
                        ));
                    }
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
                Err(message) => {
                    let outcome: Result<(), String> = Err(message.clone());
                    if open_strikes.observe(&outcome) {
                        return Err(if logic::session_end_code(&message) == "sessionExpired" {
                            message
                        } else {
                            logic::session_end(
                                "stopped",
                                format!(
                                    "event stream open timed out after {} attempts",
                                    logic::SESSION_OP_STRIKES
                                ),
                            )
                        });
                    }
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
            }
        };
        session_strikes.observe(&Ok(()));
        if let Some(flag) = &reached_connected {
            flag.store(true, std::sync::atomic::Ordering::SeqCst);
        }
        app.state::<crate::ipc_transport::Bridge>().status(serde_json::json!({"type":"status","status":"connected"}));
        let mut stream = response.bytes_stream();
        let mut parser = logic::Sse::default();
        loop {
            let chunk = match tokio::time::timeout(Duration::from_secs(45), stream.next()).await {
                Ok(Some(Ok(bytes))) => bytes,
                _ => break,
            };
            let events = parser.push(&chunk).map_err(str::to_owned)?;
            let reset = events.iter().any(|event| event.kind == "reset");
            let mut refresh = false;
            for event in events {
                if event.kind != "reset" && event.id.is_some_and(|id| id <= seq) {
                    continue;
                }
                if let Some(id) = event.id {
                    seq = id;
                }
                app.state::<crate::ipc_transport::Bridge>().broadcast(crate::ipc_transport::event_message(&event));
                app.state::<crate::ipc_transport::Bridge>().cursor.lock().unwrap().seq = Some(seq);
                if event.kind == "notify" {
                    if let Ok(data) = serde_json::from_str::<Value>(&event.data) {
                        if let Some(notification) =
                            crate::notifications::from_event(&data, &client_id)
                        {
                            crate::notify(app, notification);
                        }
                    }
                }
                if event.kind == "control" {
                    if let Ok(value) = serde_json::from_str::<Value>(&event.data) {
                        let action = value.get("action").and_then(|v| v.as_str());
                        if action == Some("notifications.request")
                            && control_targets_client(&value, &client_id)
                        {
                            crate::approvals::request_notifications_then_refresh();
                        }
                    }
                }
                // Unknown minor-version events also invalidate the snapshot.
                refresh = true;
            }
            if refresh {
                match wait_for_snapshot(app, session).await {
                    Ok(snapshot) => {
                        session_strikes.observe(&Ok(()));
                        // A reset invalidates the old sequence space; the fresh snapshot owns the cursor.
                        // Ordinary refreshes preserve the event cursor for alerts arriving during the GET.
                        // Identity/rewind reconciliation belongs to connection setup.
                        // The cached snapshot may lag events on this live connection;
                        // that is not a store rewind and must not manufacture a resync.
                        seq = logic::snapshot_seq(seq, &snapshot, reset);
                        app.state::<crate::ipc_transport::Bridge>().cursor.lock().unwrap().seq = Some(seq);
                        crate::update_tray_snapshot(app, &snapshot);
                    }
                    Err(message) => {
                        // Keep the stream; a single slow snapshot must not drop the session.
                        listen_strike(
                            &mut session_strikes,
                            Err(message),
                            "snapshot refresh while listening timed out",
                        )
                        .await?;
                    }
                }
            }
        }
        app.state::<crate::ipc_transport::Bridge>().status(serde_json::json!({"type":"status","status":"reconnecting","reason":"stream-ended"}));
        {
            // Recheck version and session on reconnect, including service upgrades.
            match session.json("/v3/hello").await {
                Ok(hello) => {
                    session_strikes.observe(&Ok(()));
                    if let Err(message) = logic::check_hello(&hello).map_err(str::to_owned) {
                        return Err(message);
                    }
                }
                Err(message) => {
                    listen_strike(
                        &mut session_strikes,
                        Err(message),
                        "hello on stream reconnect timed out",
                    )
                    .await?;
                    continue;
                }
            }
            // Check whether the cookie session is still valid before reconnecting.
            match wait_for_snapshot(app, session).await {
                Ok(snapshot) => {
                    session_strikes.observe(&Ok(()));
                    crate::update_tray_snapshot(app, &snapshot);
                    tokio::time::sleep(Duration::from_secs(2)).await;
                }
                Err(message) => {
                    listen_strike(
                        &mut session_strikes,
                        Err(message),
                        "snapshot on stream reconnect timed out",
                    )
                    .await?;
                }
            }
        }
    }
}

pub async fn watch_startup(app: AppHandle) {
    let mut reported = false;
    loop {
        tokio::time::sleep(Duration::from_secs(1)).await;
        let detail = app
            .state::<Shell>()
            .startup
            .lock()
            .unwrap()
            .diagnosis(std::time::Instant::now());
        if let Some(detail) = detail {
            if reported {
                continue;
            }
            let page = app
                .state::<Shell>()
                .diagnosis
                .lock()
                .unwrap()
                .as_ref()
                .map(|d| d.page);
            // Preserve more specific permission and installation guidance.
            if page.is_none() || matches!(page, Some("starting" | "stuck")) {
                if page != Some("stuck") {
                    desktop_log!(
                        "pacer lifecycle: sign-in stuck after 45 seconds: {}",
                        detail.error.as_deref().unwrap_or("unknown failure")
                    );
                }
                crate::diagnostic_recovery(&app, &detail);
                reported = true;
                // Wake a stream owner whose webview never completed sign-in.
                app.state::<Shell>().expired.notify_one();
            }
        } else {
            reported = false;
        }
    }
}

#[derive(Default)]
struct FirstRun {
    error: Option<logic::Diagnosis>,
    error_since: Option<std::time::Instant>,
    decision: Option<logic::Onboarding>,
    version: Option<(PathBuf, Option<std::time::SystemTime>, Option<String>)>,
    signed_in: bool,
}

enum OnboardingGate {
    Wait,
    Ready(Option<Cli>),
}

impl FirstRun {
    fn clear_error(&mut self, now: std::time::Instant, action: bool) {
        if action
            || self.error_since.is_some_and(|since| {
                now.saturating_duration_since(since) >= Duration::from_secs(10)
            })
        {
            self.error = None;
            self.error_since = None;
        }
    }

    fn page(
        &mut self,
        decision: logic::Onboarding,
        page: &mut Option<logic::Onboarding>,
    ) -> logic::Onboarding {
        if self.decision != Some(decision) {
            *page = None;
            self.decision = Some(decision);
        }
        page.unwrap_or(decision)
    }

    async fn installed_version(&mut self, cli: &Cli) -> Option<String> {
        let modified = std::fs::metadata(&cli.binary)
            .ok()
            .and_then(|metadata| metadata.modified().ok());
        if let Some((path, mtime, version)) = &self.version {
            if path == &cli.binary && *mtime == modified {
                return version.clone();
            }
        }
        let version = cli
            .run(&["--version"])
            .await
            .ok()
            .map(|version| version.trim().to_owned());
        // A transient spawn/version error must be retried; only cache successful reads.
        self.version = version
            .as_ref()
            .map(|_| (cli.binary.clone(), modified, version.clone()));
        version
    }

    async fn prepare(
        &mut self,
        app: &AppHandle,
        path: &str,
        healthy: bool,
        blocked: bool,
    ) -> OnboardingGate {
        self.clear_error(std::time::Instant::now(), false);
        let home = match required_home(std::env::var_os("HOME").as_deref()) {
            Ok(home) => home,
            Err(error) => {
                self.fail(error);
                crate::diagnostic_recovery(app, self.error.as_ref().unwrap());
                return OnboardingGate::Wait;
            }
        };
        let bundled = bundled_binary();
        let config = match app.path().app_config_dir() {
            Ok(config) => config,
            Err(error) => {
                self.fail(error.to_string());
                crate::diagnostic_recovery(app, self.error.as_ref().unwrap());
                return OnboardingGate::Wait;
            }
        };
        let (consented, keep) = consent_choice(&config);
        let external = external_binary(path, &home, bundled.as_deref());
        let mut installed = None;
        let mut remembered = false;
        if let Some(cli) = external.clone().filter(|_| !consented || keep).and_then(|binary| Cli::at(binary, path)) {
            if let Some(version) = self.installed_version(&cli).await {
                remembered = link::remembered(&config, &cli.binary.to_string_lossy(), &version);
                installed = Some(version);
            }
        }
        if blocked {
            // Discovery can reconnect a healthy service while permission/ownership guidance
            // remains visible, but must not consume setup actions or write consent.
            return OnboardingGate::Ready(Cli::find(
                path,
                bundled.as_deref(),
                external.as_deref(),
                consented,
                keep,
                remembered,
            ));
        }
        let decision = if healthy {
            logic::Onboarding::Ready
        } else {
            logic::onboarding(
                consented && (!keep || remembered),
                external.as_ref().and_then(|p| p.to_str()),
                remembered,
                bundled.is_some(),
            )
        };
        // Clear a stale Welcome/Consent override before processing a new action.
        self.page(
            decision,
            &mut app.state::<Shell>().onboarding_page.lock().unwrap(),
        );
        let shell = std::env::var("SHELL").unwrap_or_default();
        let rc = editable_rc(&home, &shell);
        let pending = app.state::<Shell>().shell_action.lock().unwrap().take();
        if let Some(action) = pending {
            self.clear_error(std::time::Instant::now(), true);
            match action {
                logic::ShellAction::Begin => {
                    *app.state::<Shell>().onboarding_page.lock().unwrap() =
                        Some(logic::Onboarding::Consent);
                }
                logic::ShellAction::RetryService => {
                    app.state::<Shell>().retry_service.store(true, Ordering::SeqCst);
                    app.state::<Shell>().service_restart_attempted_pairs.lock().unwrap().clear();
                    app.state::<Shell>().owned_install.lock().unwrap().retry_now();
                    app.state::<Shell>().startup.lock().unwrap().ready();
                    crate::recovery(app, "starting");
                }
                // The shell handles these at once (`shell_action` in main.rs); kept for
                // a request queued by an older path.
                logic::ShellAction::Download => crate::open_external(
                    &Url::parse(logic::LATEST_RELEASE_URL).unwrap(),
                ),
                logic::ShellAction::InstallLatest => crate::app_update::install_latest(app),
                logic::ShellAction::Consent { .. } | logic::ShellAction::UseApp => {
                    let replace = action == logic::ShellAction::UseApp;
                    let rc = if matches!(action, logic::ShellAction::Consent { path: true }) {
                        rc.as_deref()
                    } else {
                        None
                    };
                    // UseApp makes the app the owner and the terminal command; service sync
                    // then moves the service to the app (ADR 0036).
                    let result = bundled
                        .as_deref()
                        .ok_or_else(|| SetupError::Failed("The bundled pacer command is missing".into()))
                        .and_then(|bundled| setup_files(&home, &pacer_home(), bundled, &config, rc, replace));
                    match result {
                        Ok(()) => {
                            *app.state::<Shell>().onboarding_page.lock().unwrap() = None;
                            app.state::<Shell>().startup.lock().unwrap().ready();
                            crate::recovery(app, "starting");
                        }
                        Err(SetupError::Existing(error)) if !replace => {
                            *app.state::<Shell>().onboarding_page.lock().unwrap() =
                                Some(logic::Onboarding::Existing);
                            let mut detail = logic::diagnosis(
                                "existing",
                                external.as_ref().map(|p| p.to_string_lossy().into_owned()),
                            );
                            detail.error = Some(error);
                            detail.installed = installed.clone();
                            detail.version = Some(env!("CARGO_PKG_VERSION").into());
                            self.error = Some(detail);
                            self.error_since = Some(std::time::Instant::now());
                        }
                        Err(SetupError::Existing(error) | SetupError::Failed(error)) => {
                            self.fail(error)
                        }
                    }
                }
                logic::ShellAction::KeepMine => {
                    if let (Some(external), Some(version)) = (&external, &installed) {
                        let choice = link::KeepMine {
                            path: external.to_string_lossy().into_owned(),
                            version: version.clone(),
                        };
                        if let Err(error) = link::remember(&config, &choice)
                            .and_then(|_| write_consent(&config, false, true))
                        {
                            self.fail(error);
                        } else {
                            *app.state::<Shell>().onboarding_page.lock().unwrap() = None;
                        }
                    } else {
                        self.fail("Unable to read the installed pacer version".into());
                    }
                }
                logic::ShellAction::Relink => {
                    if let Err(error) = bundled
                        .as_deref()
                        .ok_or("The bundled pacer command is missing".to_owned())
                        .and_then(|bundled| recreate_link(&home, bundled, &config))
                    {
                        self.fail(error);
                    }
                }
                logic::ShellAction::ContinueOldService => {
                    let service_version = app
                        .state::<Shell>()
                        .diagnosis
                        .lock()
                        .unwrap()
                        .as_ref()
                        .filter(|d| matches!(d.page, "outdatedService" | "unverifiedService"))
                        .and_then(|_| {
                            app.state::<Shell>()
                                .pending_service_key
                                .lock()
                                .unwrap()
                                .clone()
                        });
                    *app.state::<Shell>().old_service_ack.lock().unwrap() = service_version;
                    *app.state::<Shell>().diagnosis.lock().unwrap() = None;
                    #[cfg(feature = "ota-fixture")]
                    desktop_log!("pacer lifecycle: fixture old-service choice processed");
                }
                logic::ShellAction::TakeoverDismiss => {
                    // "Not now" hides the offer for this exact build.
                    let digest = app.state::<Shell>().takeover.lock().unwrap().as_ref().map(|view| view.candidate.sha256.clone());
                    if let Err(error) = digest.map_or(Ok(()), |digest| logic::dismiss_takeover(&config, &digest)) {
                        self.fail(error);
                    } else {
                        crate::recovery(app, "starting");
                    }
                }
                logic::ShellAction::TakeoverConfirm { relink } => match execute_takeover(app, relink).await {
                    Ok(()) => crate::recovery(app, "starting"),
                    Err(error) => {
                        desktop_log!("pacer lifecycle: service takeover failed: {error}");
                        self.fail(error);
                    }
                },
            }
            // Re-read consent and CLI preference after the action, before any service operation.
            if self.error.is_none() && action != logic::ShellAction::Begin {
                return OnboardingGate::Wait;
            }
        }
        if let Some(detail) = &self.error {
            crate::diagnostic_recovery(app, detail);
            return OnboardingGate::Wait;
        }
        let bundle_app = std::env::current_exe().ok().is_some_and(|exe| {
            exe.to_string_lossy().contains(".app/Contents/MacOS/")
        });
        let explicit_cli = std::env::var_os("PACER_BIN")
            .is_some_and(|binary| executable(Path::new(&binary)));
        if let Some(page) = logic::recovery_for(
            bundle_app,
            bundled.is_some(),
            external.is_some() || explicit_cli,
        ) {
            crate::diagnostic_recovery(app, &logic::diagnosis(page, None));
            return OnboardingGate::Wait;
        }
        check_missing_cli(app, bundle_app && bundled.is_none());
        if missing_link(&home, bundled.as_deref(), &config)
            && !self.signed_in
            && !app.state::<Shell>().relink_dismissed.load(Ordering::SeqCst)
        {
            crate::diagnostic_recovery(app, &logic::diagnosis("relink", None));
            return OnboardingGate::Wait;
        }
        if healthy && !consented {
            if let Err(error) = write_consent(&config, false, false) {
                self.fail(error);
                crate::diagnostic_recovery(app, self.error.as_ref().unwrap());
                return OnboardingGate::Wait;
            }
            // ADR 0021: attaching to a healthy service the user did not hand over is not consent
            // to own it, so no owner record is written here; only Welcome and takeover claim it.
            *app.state::<Shell>().onboarding_page.lock().unwrap() = None;
        }
        let decision = self.page(
            decision,
            &mut app.state::<Shell>().onboarding_page.lock().unwrap(),
        );
        if decision != logic::Onboarding::Ready {
            let page = match decision {
                logic::Onboarding::Welcome => "welcome",
                logic::Onboarding::Consent => "consent",
                logic::Onboarding::Existing => "existing",
                logic::Onboarding::Ready => unreachable!(),
            };
            let mut detail = logic::diagnosis(
                page,
                external.as_ref().map(|p| p.to_string_lossy().into_owned()),
            );
            detail.rc =
                rc.map(|p| logic::display_home(&p.to_string_lossy(), &home.to_string_lossy()));
            detail.on_path = Some(profile::on_path(path, &home));
            detail.installed = installed;
            detail.version = Some(env!("CARGO_PKG_VERSION").into());
            crate::diagnostic_recovery(app, &detail);
            return OnboardingGate::Wait;
        }
        OnboardingGate::Ready(Cli::find(
            path,
            bundled.as_deref(),
            external.as_deref(),
            consented || healthy,
            keep,
            remembered,
        ))
    }

    fn fail(&mut self, error: String) {
        let mut detail = logic::diagnosis("stuck", None);
        detail.error = Some(error);
        self.error = Some(detail);
        self.error_since = Some(std::time::Instant::now());
    }
}

pub async fn run(app: AppHandle) {
    if let Err(error) = required_home(std::env::var_os("HOME").as_deref()) {
        let mut detail = logic::diagnosis("stuck", None);
        detail.error = Some(error);
        crate::diagnostic_recovery(&app, &detail);
        return;
    }
    reclaim_moved_app(&pacer_home());
    let mut leftovers_cleared = false;
    let mut path = Cli::login_path().await;
    let probe_client = Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("local health client");
    let clock = std::time::Instant::now();
    let mut lifecycle = logic::Lifecycle::default();
    let mut attempts = logic::Reconnect::default();
    let mut previous = String::new();
    let mut first_run = FirstRun::default();
    // Keep connection history after recovery clears the current session.
    let mut previously_connected = false;
    loop {
        let waiting_for_service_choice = logic::waiting_for_choice(
            app.state::<Shell>().diagnosis.lock().unwrap().as_ref().map(|d| d.page),
        );
        let delay = logic::connection_retry_delay(
            attempts.delay(std::time::Instant::now()),
            waiting_for_service_choice,
        );
        let shell = app.state::<Shell>();
        tokio::select! {
            _ = tokio::time::sleep(delay) => {},
            _ = shell.wake.notified() => {},
        }
        attempts.started(std::time::Instant::now());
        if !leftovers_cleared {
            leftovers_cleared = true;
            if recorded_owner(&pacer_home()) {
                // A transaction that may still be running is left alone and looked at again
                // on a later pass; at most ten minutes after it stops changing it is deleted.
                leftovers_cleared = !clear_old_updater_leftovers(&pacer_home()).await;
            }
        }
        let _ = tokio::time::timeout(Duration::ZERO, app.state::<Shell>().expired.notified()).await;
        if app.state::<Shell>().retry.swap(false, Ordering::SeqCst) {
            path = Cli::login_path().await;
        }
        let probe = health(&probe_client, previously_connected).await;
        lifecycle.owner = recorded_owner(&pacer_home());
        // Preserve ownership for sustained failed probes, including stale heartbeats.
        let (job, owner) = if matches!(
            probe,
            logic::HealthProbe::Refused | logic::HealthProbe::NoAnswer
        )
            // The owner may reinstall a silent service, so it must rule out a foreign job.
            || (lifecycle.owner && probe == logic::HealthProbe::Unreachable)
        {
            job_state(&pacer_home(), service_port()).await
        } else {
            (logic::JobState::Unknown, None)
        };
        let waiting = app.state::<Shell>().waiting.lock().unwrap().clone();
        let prompt = privacy_prompt();
        let permission = waiting.is_some() || prompt;
        let cli = match first_run
            .prepare(
                &app,
                &path,
                probe == logic::HealthProbe::Ready,
                job == logic::JobState::Foreign || permission,
            )
            .await
        {
            OnboardingGate::Wait => {
                lifecycle.ready();
                continue;
            }
            OnboardingGate::Ready(cli) => cli,
        };
        if app.state::<Shell>().retry_service.swap(false, Ordering::SeqCst) {
            lifecycle.retry();
        }
        let action = lifecycle.step(clock.elapsed().as_secs(), probe, job, permission);
        let reason = format!(
            "{action:?}: health={probe:?}, job={job:?}, volume_wait={}, consent_window={prompt}",
            waiting.is_some()
        );
        if reason != previous
            || matches!(
                action,
                logic::RecoveryAction::Install
                    | logic::RecoveryAction::Start
                    | logic::RecoveryAction::Restart
            )
        {
            desktop_log!("pacer lifecycle: {reason}");
            previous = reason;
        }
        let page = logic::shell_page(
            permission,
            action,
            probe,
            job,
            cli.is_some(),
            cfg!(target_os = "macos"),
        );
        let detail = match (page, &owner) {
            ("permission", _) => logic::diagnosis(page, waiting),
            ("foreign", Some(owner)) => logic::foreign_diagnosis(
                owner,
                &pacer_home(),
                service_port(),
                &std::env::var("HOME").unwrap_or_default(),
            ),
            _ => logic::diagnosis(page, None),
        };
        let holding_version_page = page == "starting"
            && probe == logic::HealthProbe::Ready
            && app
                .state::<Shell>()
                .diagnosis
                .lock()
                .unwrap()
                .as_ref()
                .is_some_and(|d| matches!(d.page, "outdatedService" | "unverifiedService" | "takeover"));
        if !holding_version_page {
            crate::diagnostic_recovery(&app, &detail);
        }
        if matches!(page, "install" | "foreign") || (permission && cli.is_none()) {
            // Nothing this shell may do: no CLI to install with, or the job serves another pacer.
            continue;
        }
        match action {
            logic::RecoveryAction::Install
            | logic::RecoveryAction::Start
            | logic::RecoveryAction::Restart => {
                if probe == logic::HealthProbe::Ready {
                    let wait = lifecycle.reinstall_wait(clock.elapsed().as_secs()).unwrap_or(0);
                    desktop_log!(
                        "pacer lifecycle: the service answers but has refused sign-in for {} s; reinstalling it (the next reinstall waits {} min)",
                        logic::UNUSABLE_SECS,
                        wait / 60
                    );
                }
                if !app.path().app_config_dir().is_ok_and(|config| consent_choice(&config).0) {
                    desktop_log!("pacer lifecycle: waiting for setup consent before service changes");
                    continue;
                }
                let mut action_job = job;
                for name in logic::service_steps(action, lifecycle.owner) {
                    match service_action(cli.as_ref(), name, action_job).await {
                        Err(error) => {
                            lifecycle.failed(clock.elapsed().as_secs());
                            if lifecycle.owner && *name == "install" {
                                // A newer release may fix a service that does not install.
                                crate::app_update::check_after_service_failure(&crate::app_update::host(&app));
                            }
                            app.state::<Shell>().startup.lock().unwrap().failed(
                                std::time::Instant::now(),
                                &format!("Service {name} failed: {error}"),
                            );
                            desktop_log!("pacer lifecycle: automatic {name} failed: {error}; polling and retrying with backoff");
                            break;
                        }
                        Ok(()) => {
                            desktop_log!("pacer lifecycle: automatic {name} succeeded");
                            if *name == "install" {
                                action_job = logic::JobState::Stopped;
                                app.state::<Shell>().owned_install.lock().unwrap().succeeded();
                            }
                        }
                    }
                }
            }
            logic::RecoveryAction::Connect => {
                if let Some(cli) = cli {
                    let result = tokio::select! {
                        result = connected(&app, &cli, &mut first_run) => result,
                        result = monitor_health(&probe_client) => result,
                    };
                    if app.state::<Shell>().session.lock().unwrap().is_some() {
                        previously_connected = true;
                        lifecycle.signed_in();
                    }
                    if let Err(mut error) = result {
                        // Resume can surface the same move / takeover codes as connected();
                        // re-dispatch those through this loop instead of the generic recovery page.
                        let mut continue_lifecycle = false;
                        loop {
                            let session_present =
                                app.state::<Shell>().session.lock().unwrap().is_some();
                            match logic::classify_connect_error(&error, session_present) {
                                logic::ConnectErrorKind::ServiceMove => {
                                    // Mutating moves run here, awaited to completion outside select!
                                    // (same pattern as TakeoverConfirm in prepare).
                                    desktop_log!(
                                        "pacer lifecycle: service move due ({error}); running outside the session"
                                    );
                                    perform_owned_service_restart(&app, &cli).await;
                                    continue_lifecycle = true;
                                    break;
                                }
                                logic::ConnectErrorKind::WaitForUserChoice => {
                                    desktop_log!("pacer lifecycle: live service release needs user review; waiting for choice");
                                    continue_lifecycle = true;
                                    break;
                                }
                                logic::ConnectErrorKind::TrySessionReuse => {
                                    match resume_signed_in_session(
                                        &app,
                                        &cli,
                                        &probe_client,
                                        &error,
                                    )
                                    .await
                                    {
                                        Ok(()) => {
                                            continue_lifecycle = true;
                                            break;
                                        }
                                        Err(next) => {
                                            error = next;
                                            continue;
                                        }
                                    }
                                }
                                logic::ConnectErrorKind::Recover => {
                                    let now = clock.elapsed().as_secs();
                                    let shown = match lifecycle.reinstall_wait(now) {
                                        Some(wait) => format!(
                                            "{}. pacer reinstalled the service and tries again in {} min; Try again retries now",
                                            logic::startup_error(&error),
                                            wait.div_ceil(60)
                                        ),
                                        None => logic::startup_error(&error).to_owned(),
                                    };
                                    app.state::<Shell>().startup.lock().unwrap().failed(
                                        std::time::Instant::now(),
                                        &shown,
                                    );

                                    desktop_log!(
                                        "pacer lifecycle: connection ended ({error}); rechecking automatically"
                                    );
                                    if app.state::<Shell>().session.lock().unwrap().is_some() {
                                        lifecycle.ready();
                                    } else {
                                        // No session: the next sign-in waits, and an owner whose
                                        // service keeps refusing reinstalls it (ADR 0034).
                                        lifecycle.connect_failed(clock.elapsed().as_secs());
                                    }
                                    let page = logic::recovery_page(&error);
                                    // A service too old to use while the install that would
                                    // replace it is failing: say why, with Try again.
                                    let failure = {
                                        let shell = app.state::<Shell>();
                                        let install = shell.owned_install.lock().unwrap();
                                        logic::unusable_old_service_page(page, install.failing())
                                            .then(|| (logic::owned_install_headline(&install), logic::owned_install_reason(&install)))
                                    };
                                    let mut detail = logic::diagnosis(page, None);
                                    if let Some((headline, reason)) = failure {
                                        detail = logic::diagnosis("stuck", None);
                                        detail.error = Some(format!("{headline}. {reason}"));
                                    }
                                    crate::diagnostic_recovery(&app, &detail);
                                    break;
                                }
                            }
                        }
                        if continue_lifecycle {
                            continue;
                        }
                    }
                } else {
                    desktop_log!(
                        "pacer lifecycle: CLI unavailable for authentication; searching again"
                    );
                    // Guard only: shell_page already shows "install" and skips this pass when no CLI is found.
                    crate::recovery(&app, "install");
                }
            }
            logic::RecoveryAction::Protocol => crate::recovery(&app, "protocol"),
            // While backing off, the failed action stays the error on the page.
            logic::RecoveryAction::Wait if lifecycle.failing() || lifecycle.connect_backoff() => {}
            logic::RecoveryAction::Wait => {
                app.state::<Shell>().startup.lock().unwrap().failed(std::time::Instant::now(), match probe {
                    logic::HealthProbe::NoAnswer => "The local service accepts connections but is not answering health checks",
                    logic::HealthProbe::Unreachable => "The local service cannot be reached",
                    _ => "Waiting for the local service to start",
                });
            }
            logic::RecoveryAction::Foreign => {}
        }
    }
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    async fn session_reuse_probe_classifies_same_identity_expired_and_changed() {
        use std::io::{Read, Write};
        let hello = r#"{"protocol":"3.0.0","previous":"2.0.0","pacer":"0.20.0","ops":[],"events":[],"coreBuild":{"buildId":"a"}}"#;
        let changed = r#"{"protocol":"3.0.0","previous":"2.0.0","pacer":"0.20.1","ops":[],"events":[],"coreBuild":{"buildId":"b"}}"#;
        for (status, body, expected) in [
            (200, hello, Ok(crate::logic::SessionReuseProbe::SameIdentity)),
            (401, "", Ok(crate::logic::SessionReuseProbe::SessionExpired)),
            (200, changed, Ok(crate::logic::SessionReuseProbe::IdentityChanged)),
            (200, "", Err("protocol")),
        ] {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let origin = format!("http://{}", listener.local_addr().unwrap());
            let server = std::thread::spawn(move || {
                let (mut stream, _) = listener.accept().unwrap();
                let mut request = [0; 4096];
                // Partial read is enough for the request line; assert the amount so clippy
                // accepts the intentional short read (client is still waiting for our reply).
                assert!(stream.read(&mut request).unwrap() > 0);
                write!(
                    stream,
                    "HTTP/1.1 {status} Test\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .unwrap();
            });
            let session = super::Session::for_capture_test(
                reqwest::Client::builder().no_proxy().build().unwrap(),
                origin.clone(),
            );
            *session.reuse_fingerprint.lock().unwrap() = super::session_reuse_fingerprint(
                &origin,
                "",
                &serde_json::json!({
                    "protocol":"3.0.0",
                    "pacer":"0.20.0",
                    "coreBuild":{"buildId":"a"}
                }),
            );
            let result = super::classify_session_reuse_probe(&session).await;
            server.join().unwrap();
            match expected {
                Ok(probe) => assert_eq!(result, Ok(probe), "HTTP {status}"),
                Err(code) => assert_eq!(result, Err(code.to_owned()), "HTTP {status}"),
            }
        }
    }

    #[test]
    fn resume_carries_capture_token_from_session_or_re_register() {
        // Structural: resume must pass a capture credential into keep_session_alive.
        // Prefer a fresh capture_worker from re-register; otherwise keep the session's.
        assert_eq!(
            super::resume_capture_token(
                Some("prior-token".into()),
                Some(&serde_json::json!({"capture_worker":"fresh-token"}))
            ),
            Some("fresh-token".into())
        );
        assert_eq!(
            super::resume_capture_token(Some("prior-token".into()), None),
            Some("prior-token".into())
        );
        assert_eq!(
            super::resume_capture_token(
                Some("prior-token".into()),
                Some(&serde_json::json!({}))
            ),
            Some("prior-token".into())
        );
        assert_eq!(super::resume_capture_token(None, None), None);
    }

    #[tokio::test]
    async fn ensure_registered_client_returns_reuse_failed_when_re_register_fails() {
        // Call-site proof for C1: heartbeat rejected → re-register 500 must be reuseFailed.
        // A plain "stopped" here would let the Connect arm call resume again forever.
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            for expected in [
                "post /v3/ops/client.heartbeat ",
                "post /v3/ops/client.register ",
            ] {
                let (mut stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(std::time::Duration::from_secs(5)))
                    .unwrap();
                let mut request = Vec::new();
                loop {
                    let mut buffer = [0; 1024];
                    let length = match stream.read(&mut buffer) {
                        Ok(0) => break,
                        Ok(n) => n,
                        Err(_) => break,
                    };
                    request.extend_from_slice(&buffer[..length]);
                    if request.windows(4).any(|w| w == b"\r\n\r\n") {
                        break;
                    }
                }
                let request = String::from_utf8_lossy(&request).to_lowercase();
                assert!(
                    request.starts_with(expected),
                    "expected {expected:?}, got {}",
                    request.lines().next().unwrap_or("")
                );
                write!(
                    stream,
                    "HTTP/1.1 500 Internal Server Error\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                )
                .unwrap();
            }
        });
        let session = super::Session::for_capture_test(
            reqwest::Client::builder().no_proxy().build().unwrap(),
            origin,
        );
        let result = super::ensure_registered_client(&session, "prior-client").await;
        server.join().unwrap();
        let Err(err) = result else {
            panic!("re-register 500 must end resume with reuseFailed");
        };
        assert_eq!(crate::logic::session_end_code(&err), "reuseFailed");
        assert!(
            err.contains("client re-register failed"),
            "detail must name the register step: {err}"
        );
        assert!(
            !crate::logic::session_reuse_eligible(&err),
            "{err} must not re-enter TrySessionReuse"
        );
        assert_eq!(
            crate::logic::classify_connect_error(&err, true),
            crate::logic::ConnectErrorKind::Recover
        );
    }

    #[test]
    fn session_reuse_decision_matches_probe_outcomes() {
        use crate::logic::{
            session_reuse_decision, SessionReuseDecision, SessionReuseProbe,
        };
        assert_eq!(
            session_reuse_decision("stopped", SessionReuseProbe::SameIdentity),
            SessionReuseDecision::Reuse
        );
        assert_eq!(
            session_reuse_decision("diagnose", SessionReuseProbe::SessionExpired),
            SessionReuseDecision::FullSignIn
        );
        assert_eq!(
            session_reuse_decision("stopped", SessionReuseProbe::IdentityChanged),
            SessionReuseDecision::FullSignIn
        );
        assert_eq!(
            session_reuse_decision("stopped", SessionReuseProbe::TransientFailure),
            SessionReuseDecision::RetryProbe
        );
        assert_eq!(
            session_reuse_decision("sessionExpired", SessionReuseProbe::SameIdentity),
            SessionReuseDecision::FullSignIn
        );
    }

    #[tokio::test]
    async fn listen_strikes_tolerate_one_miss_and_detail_stopped_on_exhaustion() {
        let mut strikes = crate::logic::SessionOpStrikes::default();
        assert!(
            super::listen_strike(
                &mut strikes,
                Err("stopped".into()),
                "hello while listening timed out",
            )
            .await
            .is_ok()
        );
        assert!(
            super::listen_strike(
                &mut strikes,
                Err(crate::logic::session_end("stopped", "/v3/hello timed out")),
                "hello while listening timed out",
            )
            .await
            .is_ok()
        );
        let ended = super::listen_strike(
            &mut strikes,
            Err("stopped".into()),
            "hello while listening timed out",
        )
        .await;
        assert_eq!(
            ended,
            Err(crate::logic::session_end(
                "stopped",
                "hello while listening timed out"
            ))
        );
        let mut expired = crate::logic::SessionOpStrikes::default();
        assert_eq!(
            super::listen_strike(
                &mut expired,
                Err("sessionExpired".into()),
                "ignored",
            )
            .await,
            Err("sessionExpired".into())
        );
    }



    #[tokio::test]
    async fn health_gateway_http_bodies_respect_connection_history() {
        use std::io::{Read, Write};
        for (status, body, prior, expected) in [
            (502, "<html>Bad Gateway</html>", true, crate::logic::HealthProbe::NoAnswer),
            (502, "", true, crate::logic::HealthProbe::NoAnswer),
            (502, "<html>Bad Gateway</html>", false, crate::logic::HealthProbe::Invalid),
            (502, "", false, crate::logic::HealthProbe::Invalid),
            (200, "<html>bad hello</html>", true, crate::logic::HealthProbe::Invalid),
        ] {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let port = listener.local_addr().unwrap().port();
            let server = std::thread::spawn(move || {
                // The lifecycle checks the TCP listener before requesting /health.
                drop(listener.accept().unwrap());
                let (mut stream, _) = listener.accept().unwrap();
                let mut request = [0; 4096];
                stream.read(&mut request).unwrap();
                write!(stream, "HTTP/1.1 {status} Test\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
            });
            let client = reqwest::Client::builder().no_proxy().build().unwrap();
            let probe = super::health_on_port(&client, port, prior).await;
            server.join().unwrap();
            assert_eq!(probe, expected, "HTTP {status}, {body:?}, prior={prior}");
        }
    }
    #[tokio::test]
    async fn hello_http_failures_and_malformed_success_are_distinct() {
        use std::io::{Read, Write};
        for (status, body, expected) in [
            (502, "<html>Bad Gateway</html>", "stopped"),
            (502, "", "stopped"),
            (200, "<html>Bad Gateway</html>", "protocol"),
            (200, "", "protocol"),
            (200, "{}", "protocol"),
            (200, r#"{"protocol":"4.0.0"}"#, "oldApp"),
        ] {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let origin = format!("http://{}", listener.local_addr().unwrap());
            let server = std::thread::spawn(move || {
                let (mut stream, _) = listener.accept().unwrap();
                let mut request = [0; 4096];
                stream.read(&mut request).unwrap();
                write!(stream, "HTTP/1.1 {status} Test\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
            });
            let session = super::Session::for_capture_test(reqwest::Client::builder().no_proxy().build().unwrap(), origin);
            let result = match session.json("/v3/hello").await {
                Ok(hello) => crate::logic::check_hello(&hello).map_err(str::to_owned),
                Err(error) => Err(error),
            };
            server.join().unwrap();
            assert_eq!(result, Err(expected.to_owned()), "HTTP {status}, {body:?}");
            let page = crate::logic::recovery_page(expected);
            assert_eq!(crate::logic::recovery_status(page), if expected == "stopped" { "reconnecting" } else { "incompatible" });
        }
    }



    use super::*;
    use std::io::{Read, Write};
    struct TempDir(PathBuf);
    impl TempDir {
        fn new() -> Self {
            static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let path = std::env::temp_dir().join(format!(
                "pacer-onboarding-{}-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos(),
                NEXT.fetch_add(1, Ordering::Relaxed),
            ));
            std::fs::create_dir(&path).unwrap();
            Self(path)
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn version_recovery_matches_loaded_arguments_by_realpath_and_home_and_port() {
        let dir = TempDir::new();
        let binary = dir.0.join("pacer");
        let linked = dir.0.join("terminal-pacer");
        std::fs::write(&binary, "cli").unwrap();
        std::os::unix::fs::symlink(&binary, &linked).unwrap();
        let output = format!("job = {{\n\targuments = {{\n\t\t{}\n\t\tserve\n\t}}\n\tenvironment = {{\n\t\tPACER_HOME => {}\n\t\tPACER_PORT => 5321\n\t}}\n}}", linked.display(), dir.0.display());
        assert!(loaded_job_matches(&output, &binary, &dir.0, 5321, &dir.0));
        assert!(!loaded_job_matches(&output, &binary, &dir.0, 4317, &dir.0));
        assert!(!loaded_job_matches(&output, &binary, &dir.0.join("other"), 5321, &dir.0));
        let other = dir.0.join("other-cli");
        std::fs::write(&other, "cli").unwrap();
        assert!(!loaded_job_matches(&output, &other, &dir.0, 5321, &dir.0));
        assert!(!loaded_job_matches("", &binary, &dir.0, 5321, &dir.0));
        std::fs::remove_file(&binary).unwrap();
        assert!(!loaded_job_matches(&output, &linked, &dir.0, 5321, &dir.0));
    }

    #[test]
    fn relink_action_cannot_create_a_link_before_consent_or_after_keep_mine() {
        let dir = TempDir::new();
        let config = dir.0.join("config");
        let bundled = dir.0.join("pacer");
        std::fs::write(&bundled, "cli").unwrap();
        assert!(recreate_link(&dir.0, &bundled, &config).is_err());
        assert!(!link::link_path(&dir.0).exists());
        write_consent(&config, false, true).unwrap();
        assert!(recreate_link(&dir.0, &bundled, &config).is_err());
        write_consent(&config, false, false).unwrap();
        recreate_link(&dir.0, &bundled, &config).unwrap();
        assert_eq!(std::fs::read_link(link::link_path(&dir.0)).unwrap(), bundled);
    }

    #[test]
    fn first_run_error_clears_at_ten_seconds_or_next_action() {
        let now = std::time::Instant::now();
        let mut state = FirstRun::default();
        state.fail("temporary failure".into());
        state.error_since = Some(now);
        state.clear_error(now + Duration::from_secs(9), false);
        assert!(state.error.is_some());
        state.clear_error(now + Duration::from_secs(10), false);
        assert!(state.error.is_none());
        state.fail("retry failure".into());
        state.clear_error(now, true);
        assert!(state.error.is_none());
    }

    #[test]
    fn onboarding_override_is_cleared_when_the_decision_changes() {
        let mut state = FirstRun::default();
        let mut page = None;
        assert_eq!(
            state.page(logic::Onboarding::Welcome, &mut page),
            logic::Onboarding::Welcome
        );
        page = Some(logic::Onboarding::Consent);
        assert_eq!(
            state.page(logic::Onboarding::Welcome, &mut page),
            logic::Onboarding::Consent
        );
        assert_eq!(
            state.page(logic::Onboarding::Existing, &mut page),
            logic::Onboarding::Existing
        );
        assert_eq!(page, None);
        page = Some(logic::Onboarding::Existing);
        assert_eq!(
            state.page(logic::Onboarding::Ready, &mut page),
            logic::Onboarding::Ready
        );
        assert_eq!(page, None);
    }

    #[test]
    fn missing_home_does_not_become_a_relative_install_path() {
        assert_eq!(required_home(None), Err("HOME is not set".into()));
        assert_eq!(
            required_home(Some(std::ffi::OsStr::new(""))),
            Err("HOME is not set".into())
        );
    }

    #[test]
    fn consent_offers_only_editable_regular_or_missing_profiles() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let dir = TempDir::new();
        let rc = dir.0.join(".zshrc");
        assert_eq!(editable_rc(&dir.0, "/bin/zsh"), Some(rc.clone()));
        std::fs::write(&rc, "original").unwrap();
        assert_eq!(editable_rc(&dir.0, "/bin/zsh"), Some(rc.clone()));
        std::fs::set_permissions(&rc, std::fs::Permissions::from_mode(0o444)).unwrap();
        assert_eq!(editable_rc(&dir.0, "/bin/zsh"), None);
        std::fs::remove_file(&rc).unwrap();
        symlink(dir.0.join("missing"), &rc).unwrap();
        assert_eq!(editable_rc(&dir.0, "/bin/zsh"), None);
        assert_eq!(editable_rc(&dir.0, "/bin/fish"), None);
    }

    #[tokio::test]
    async fn version_probe_is_cached_by_path_and_mtime() {
        use std::os::unix::fs::PermissionsExt;
        let dir = TempDir::new();
        let binary = dir.0.join("pacer");
        std::fs::write(
            &binary,
            "#!/bin/sh\necho probe >> \"$PACER_HOME/probes\"\necho 0.2.3\n",
        )
        .unwrap();
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o700)).unwrap();
        let cli = Cli {
            binary: binary.clone(),
            path: "/usr/bin:/bin".into(),
            pacer_home: dir.0.clone(),
        };
        let mut state = FirstRun::default();
        assert_eq!(
            state.installed_version(&cli).await.as_deref(),
            Some("0.2.3")
        );
        assert_eq!(
            state.installed_version(&cli).await.as_deref(),
            Some("0.2.3")
        );
        assert_eq!(
            std::fs::read_to_string(dir.0.join("probes")).unwrap(),
            "probe\n"
        );
        let modified = std::fs::metadata(&binary).unwrap().modified().unwrap();
        std::fs::File::open(&binary)
            .unwrap()
            .set_modified(modified + Duration::from_secs(2))
            .unwrap();
        state.installed_version(&cli).await;
        let other = dir.0.join("other");
        std::fs::copy(&binary, &other).unwrap();
        let other = Cli {
            binary: other,
            ..cli
        };
        state.installed_version(&other).await;
        assert_eq!(
            std::fs::read_to_string(dir.0.join("probes")).unwrap(),
            "probe\nprobe\nprobe\n"
        );
    }

    #[tokio::test]
    async fn a_failed_version_probe_can_recover_without_changing_the_binary() {
        use std::os::unix::fs::PermissionsExt;
        let dir = TempDir::new();
        let binary = dir.0.join("pacer");
        std::fs::write(
            &binary,
            "#!/bin/sh\nif [ -f \"$PACER_HOME/ready\" ]; then echo 0.2.3; else exit 1; fi\n",
        )
        .unwrap();
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o700)).unwrap();
        let cli = Cli {
            binary,
            path: "/usr/bin:/bin".into(),
            pacer_home: dir.0.clone(),
        };
        let mut state = FirstRun::default();
        assert_eq!(state.installed_version(&cli).await, None);
        std::fs::write(dir.0.join("ready"), "").unwrap();
        assert_eq!(
            state.installed_version(&cli).await.as_deref(),
            Some("0.2.3")
        );
    }





    #[test]
    fn setup_records_consent_only_after_link_and_opt_in_profile_succeed() {
        use std::os::unix::fs::PermissionsExt;
        let dir = TempDir::new();
        let bundled = dir.0.join("bundled");
        std::fs::write(&bundled, "cli").unwrap();
        let config = dir.0.join("config");
        let rc = dir.0.join(".zshrc");
        std::fs::write(&rc, "# custom\n").unwrap();
        setup_files(&dir.0, &dir.0.join(".pacer"), &bundled, &config, None, false).unwrap();
        // The owner record lands in the passed pacer home, never the real one.
        assert!(dir.0.join(".pacer/owner.json").exists());
        assert_eq!(std::fs::read_to_string(&rc).unwrap(), "# custom\n");
        let record: Value =
            serde_json::from_slice(&std::fs::read(config.join("consent.json")).unwrap()).unwrap();
        assert_eq!(record["path"], false);
        assert_eq!(record["keep"], false);
        assert!(record["at"].as_str().unwrap().ends_with('Z'));
        assert_eq!(
            std::fs::metadata(config.join("consent.json"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        assert_eq!(
            std::fs::metadata(&config).unwrap().permissions().mode() & 0o777,
            0o700
        );
        setup_files(&dir.0, &dir.0.join(".pacer"), &bundled, &config, Some(&rc), false).unwrap();
        let record: Value =
            serde_json::from_slice(&std::fs::read(config.join("consent.json")).unwrap()).unwrap();
        assert_eq!(record["path"], true);
        assert_eq!(
            std::fs::read_to_string(&rc).unwrap(),
            format!("# custom\n{}", profile::BLOCK)
        );
    }

    #[test]
    fn setup_refuses_foreign_link_and_failed_profile_without_recording_consent() {
        let dir = TempDir::new();
        let config = dir.0.join("config");
        let bundled = dir.0.join("bundled");
        std::fs::write(&bundled, "cli").unwrap();
        std::fs::create_dir_all(dir.0.join(".local/bin")).unwrap();
        std::fs::write(link::link_path(&dir.0), "existing").unwrap();
        assert!(matches!(
            setup_files(&dir.0, &dir.0.join(".pacer"), &bundled, &config, None, false),
            Err(SetupError::Existing(_))
        ));
        assert!(!config.join("consent.json").exists());
        assert!(matches!(
            setup_files(&dir.0, &dir.0.join(".pacer"), &bundled, &config, Some(&dir.0), true),
            Err(SetupError::Failed(_))
        ));
        assert!(!config.join("consent.json").exists());
        // UseApp kept the other command as a dated backup before the profile edit failed.
        let backup = std::fs::read_dir(dir.0.join(".local/bin"))
            .unwrap()
            .flatten()
            .find(|entry| entry.file_name().to_string_lossy().starts_with("pacer.pre-app-"))
            .unwrap()
            .path();
        assert_eq!(std::fs::read_to_string(backup).unwrap(), "existing");
    }

    #[test]
    fn use_app_replaces_the_remembered_keep_mine_choice() {
        let dir = TempDir::new();
        let config = dir.0.join("config");
        let bundled = dir.0.join("bundled");
        std::fs::write(&bundled, "cli").unwrap();
        link::remember(
            &config,
            &link::KeepMine {
                path: "/external/pacer".into(),
                version: "0.2.3".into(),
            },
        )
        .unwrap();
        setup_files(&dir.0, &dir.0.join(".pacer"), &bundled, &config, None, true).unwrap();
        assert!(!link::remembered(&config, "/external/pacer", "0.2.3"));
    }

    #[test]
    fn use_app_takes_over_the_terminal_command_and_records_the_app_as_owner() {
        let dir = TempDir::new();
        let config = dir.0.join("config");
        let bundled = dir.0.join("bundled");
        std::fs::write(&bundled, "cli").unwrap();
        std::fs::create_dir_all(dir.0.join(".local/bin")).unwrap();
        std::fs::write(link::link_path(&dir.0), "formula build").unwrap();
        setup_files(&dir.0, &dir.0.join(".pacer"), &bundled, &config, None, true).unwrap();
        // ADR 0036: the takeover is the owner record and the terminal command. Service sync
        // then registers the service to the owner's CLI (`service_restart_decision`).
        assert_eq!(std::fs::read_link(link::link_path(&dir.0)).unwrap(), bundled);
        let owner = crate::owner::read_owner(&dir.0.join(".pacer")).unwrap();
        assert_eq!((owner.owner.as_str(), Path::new(&owner.executable)), ("desktop", bundled.as_path()));
        assert!(consented_to_app_service(&config));
        let decision = logic::service_restart_decision(logic::ServiceRestartInput {
            app: "1.0.0",
            live_service: Some("1.0.0"),
            job_state: logic::JobState::Running,
            owner: true,
            owned: false,
            registered_elsewhere: true,
            attached: false,
            already_attempted: false,
        });
        assert_eq!(decision, logic::ServiceRestartDecision::Restart);
    }

    #[test]
    fn consent_replacement_is_atomic_and_keep_is_explicit() {
        let dir = TempDir::new();
        write_consent(&dir.0, false, true).unwrap();
        let old = dir.0.join("old");
        std::fs::hard_link(dir.0.join("consent.json"), &old).unwrap();
        write_consent(&dir.0, true, false).unwrap();
        let previous: Value = serde_json::from_slice(&std::fs::read(old).unwrap()).unwrap();
        let current: Value =
            serde_json::from_slice(&std::fs::read(dir.0.join("consent.json")).unwrap()).unwrap();
        assert_eq!(previous["keep"], true);
        assert_eq!(current["keep"], false);
        assert_eq!(std::fs::read_dir(&dir.0).unwrap().count(), 2);
    }

    #[test]
    fn external_discovery_skips_a_desktop_executable_copied_onto_path() {
        use std::os::unix::fs::PermissionsExt;
        let dir = TempDir::new();
        let local = dir.0.join(".local/bin");
        let brew = dir.0.join("brew");
        std::fs::create_dir_all(&local).unwrap();
        std::fs::create_dir(&brew).unwrap();
        let mut gui = b"gui ".to_vec();
        gui.extend_from_slice(&pacer_desktop::packaging::DESKTOP_EXECUTABLE_MARKER);
        std::fs::write(local.join("pacer"), gui).unwrap();
        std::fs::write(brew.join("pacer"), "cli").unwrap();
        for path in [local.join("pacer"), brew.join("pacer")] {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        let path = format!("{}:{}", local.display(), brew.display());
        assert_eq!(external_binary(&path, &dir.0, None), Some(brew.join("pacer")));
    }

    #[test]
    fn external_discovery_excludes_bundle_and_its_terminal_link() {
        use std::os::unix::fs::PermissionsExt;
        let dir = TempDir::new();
        let bin = dir.0.join("app");
        let external = dir.0.join("external");
        std::fs::create_dir(&bin).unwrap();
        std::fs::create_dir(&external).unwrap();
        for path in [bin.join("pacer"), external.join("pacer")] {
            std::fs::write(&path, "cli").unwrap();
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        let bundled = bin.join("pacer");
        link::create(&dir.0, &bundled, false).unwrap();
        let path = format!(
            "{}:{}:{}",
            bin.display(),
            dir.0.join(".local/bin").display(),
            external.display()
        );
        assert_eq!(
            external_binary(&path, &dir.0, Some(&bundled)),
            Some(external.join("pacer"))
        );
        // The app's own runs register the bundle path, never the terminal link to it.
        assert_eq!(install_binary(Some(&bundled), &bundled), Some(bundled.clone()));
        assert_eq!(install_binary(Some(&bundled), &external.join("pacer")), None);
    }

    #[test]
    fn after_an_owned_install_the_next_launch_neither_restarts_nor_pauses() {
        // B2: the owned install registers the bundle path, and service sync accepts it (and a
        // terminal link to it) as the app's program, so a second launch is a no-op.
        let dir = TempDir::new();
        let bundled = dir.0.join("pacer.app/Contents/Resources/pacer");
        std::fs::create_dir_all(bundled.parent().unwrap()).unwrap();
        std::fs::write(&bundled, "cli").unwrap();
        link::create(&dir.0, &bundled, false).unwrap();
        let registered = install_binary(Some(&bundled), &bundled).unwrap();
        for program in [registered.as_path(), link::link_path(&dir.0).as_path()] {
            assert!(logic::is_app_program(program, &bundled), "{program:?}");
            let decision = logic::service_restart_decision(logic::ServiceRestartInput {
                app: "1.0.0",
                live_service: Some("1.0.0"),
                job_state: logic::JobState::Running,
                owner: true,
                owned: false,
                registered_elsewhere: !logic::is_app_program(program, &bundled),
                attached: false,
                already_attempted: false,
            });
            // No restart means `perform_owned_service_restart`, and its `work.pause`, never runs.
            assert_eq!(decision, logic::ServiceRestartDecision::NoRestart, "{program:?}");
        }
        // A terminal link to another install is another executable.
        let formula = dir.0.join("Cellar/pacer");
        std::fs::create_dir_all(formula.parent().unwrap()).unwrap();
        std::fs::write(&formula, "formula").unwrap();
        let other = dir.0.join("other-link");
        std::os::unix::fs::symlink(&formula, &other).unwrap();
        assert!(!logic::is_app_program(&other, &bundled));
    }

    #[tokio::test]
    #[ignore = "requires loopback socket access"]
    async fn bearer_is_only_used_for_post_exchange_then_memory_cookie() {
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = server.local_addr().unwrap();
        let worker = std::thread::spawn(move || {
            for n in 0..4 {
                let (mut connection, _) = server.accept().unwrap();
                connection
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let mut request = Vec::new();
                loop {
                    let mut buffer = [0; 1024];
                    let length = connection.read(&mut buffer).unwrap();
                    request.extend_from_slice(&buffer[..length]);
                    if length == 0 || request.windows(4).any(|w| w == b"\r\n\r\n") {
                        break;
                    }
                }
                let request = String::from_utf8(request).unwrap().to_lowercase();
                if n==2 {assert!(request.contains("x-pacer-client: app\r\n"));}
                else {assert!(request.contains(concat!("x-pacer-client: desktop/",env!("CARGO_PKG_VERSION"),"\r\n")));}
                assert!(!request.contains("x-pacer-client-instance:"));
                assert!(request.contains(&format!("host: {address}")));
                let response = if n == 0 {
                    assert!(request.starts_with("post /v3/session/exchange "));
                    assert!(request.contains("authorization: bearer test-token"));
                    assert!(!request.contains("cookie:"));
                    "HTTP/1.1 204 No Content\r\nSet-Cookie: pacer_session=test-session; HttpOnly; SameSite=Strict; Path=/\r\nConnection: close\r\n\r\n".to_owned()
                } else {
                    assert!(!request.contains("authorization:"));
                    assert!(request.contains("cookie: pacer_session=test-session"));
                    if n == 1 {
                        assert!(request.starts_with("get /v3/hello "));
                    } else if n == 2 {
                        assert!(request.starts_with("post /v3/ops/client.register "));
                        assert!(request.contains(&format!("origin: http://{address}")));
                    } else {
                        assert!(request.starts_with("get /v3/snapshot "));
                    }
                    let body = if n == 1 {
                        r#"{"protocol":"3.0.0"}"#
                    } else if n == 2 {
                        r#"{"result":{"client_id":"test-client"}}"#
                    } else {
                        r#"{"protocol":"3.0.0","seq":1000000000003,"snapshot":{"service":{"waiting":{"kind":"folder","path":"/tmp/repo","since":1}}}}"#
                    };
                    format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len())
                };
                connection.write_all(response.as_bytes()).unwrap();
            }
        });
        let auth =
            logic::auth_url(&format!("http://{address}/app/auth?code=webview-only")).unwrap();
        let session = Session::exchange(&auth, "test-token".into()).await.unwrap();
        session.op("client.register", &serde_json::json!({"kind":"desktop","notifier":true,"version":env!("CARGO_PKG_VERSION")})).await.unwrap();
        let snapshot = session.json("/v3/snapshot").await.unwrap();
        assert_eq!(snapshot["seq"], 1000000000003_u64);
        assert_eq!(logic::volume_waiting(&snapshot), None);
        worker.join().unwrap();
    }
}

fn service_port() -> u16 {
    std::env::var("PACER_PORT")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(4317)
}
async fn health(client: &Client, previously_connected: bool) -> logic::HealthProbe {
    health_on_port(client, service_port(), previously_connected).await
}
async fn health_on_port(client: &Client, port: u16, previously_connected: bool) -> logic::HealthProbe {
    use logic::HealthProbe;
    match tokio::time::timeout(
        Duration::from_secs(2),
        tokio::net::TcpStream::connect((std::net::Ipv4Addr::LOCALHOST, port)),
    )
    .await
    {
        Ok(Ok(socket)) => drop(socket),
        Ok(Err(e)) if e.kind() == std::io::ErrorKind::ConnectionRefused => {
            return HealthProbe::Refused
        }
        _ => return HealthProbe::Unreachable,
    }
    // Include the body in the timeout; one slow reply never triggers a restart.
    match tokio::time::timeout(Duration::from_secs(2), async {
        let response = client
            .get(format!("http://127.0.0.1:{port}/health"))
            .send()
            .await?;
        let status = response.status().as_u16();
        // Classify failed HTTP responses before decoding: gateways may return HTML
        // or no body. Only successful malformed responses indicate a protocol error.
        if status != 200 {
            return Ok(logic::health_response_for_connection(status, &Value::Null, previously_connected));
        }
        response.json::<Value>().await.map(|value| logic::health_response_for_connection(status, &value, previously_connected))
    })
    .await
    {
        Ok(Ok(probe)) => probe,
        Ok(Err(e)) if e.is_decode() => HealthProbe::Invalid,
        _ => HealthProbe::NoAnswer,
    }
}
async fn manager_output(program: &str, args: &[String]) -> Result<std::process::Output, String> {
    let mut command = Command::new(program);
    command.args(args).kill_on_drop(true);
    tokio::time::timeout(Duration::from_secs(3), command.output())
        .await
        .map_err(|_| "Service manager timed out".to_owned())?
        .map_err(|_| "Unable to run service manager".to_owned())
}
#[cfg(target_os = "macos")]
fn launchctl_args(action: &str) -> Result<Vec<String>, String> {
    extern "C" {
        fn getuid() -> u32;
    }
    let uid = unsafe { getuid() };
    #[cfg(feature = "ota-fixture")]
    {
        // `fixture_policy` returns a lease only while it is live.
        let policy = pacer_desktop::build_config::fixture_policy().ok_or("Fixture lease unavailable")?;
        if !same_path(&pacer_home(), &policy.home) || service_port() != policy.port {
            return Err("Fixture service scope mismatch".into());
        }
        return Ok(logic::launchctl_args(uid, action)
            .into_iter()
            .map(|arg| arg.replace("com.pacer.serve", &policy.service_label))
            .collect());
    }
    #[cfg(not(feature = "ota-fixture"))]
    Ok(logic::launchctl_args(uid, action))
}
async fn job_state(home: &Path, port: u16) -> (logic::JobState, Option<logic::JobOwner>) {
    use logic::JobState;
    let default_home = PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".pacer");
    let owned = |env: &[(String, String)]| {
        logic::foreign_owner(env, &default_home.to_string_lossy(), home, port)
    };
    #[cfg(target_os = "macos")]
    {
        let args = match launchctl_args("print") {
            Ok(args) => args,
            Err(_) => return (JobState::Unknown, None),
        };
        match manager_output("/bin/launchctl", &args).await {
            Ok(output) if output.status.success() => {
                let text = String::from_utf8_lossy(&output.stdout);
                if let Some(owner) = owned(&logic::launchd_environment(&text)) {
                    (JobState::Foreign, Some(owner))
                } else if text.lines().any(|line| line.trim() == "state = running") {
                    (JobState::Running, None)
                } else {
                    (JobState::Stopped, None)
                }
            }
            Ok(_) => (JobState::NotLoaded, None),
            Err(_) => (JobState::Unknown, None),
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        let args = [
            "--user",
            "show",
            "pacer-serve.service",
            "--property=LoadState",
            "--property=ActiveState",
            "--property=Environment",
        ]
        .map(String::from);
        match manager_output("systemctl", &args).await {
            Ok(output) => {
                let text = String::from_utf8_lossy(&output.stdout);
                if text.lines().any(|line| line == "LoadState=not-found") {
                    (JobState::NotLoaded, None)
                } else if !output.status.success() {
                    (JobState::Unknown, None)
                } else if let Some(owner) = owned(&logic::systemd_environment(&text)) {
                    (JobState::Foreign, Some(owner))
                } else if text
                    .lines()
                    .any(|line| line == "ActiveState=active" || line == "ActiveState=activating")
                {
                    (JobState::Running, None)
                } else if text.lines().any(|line| line == "LoadState=loaded") {
                    (JobState::Stopped, None)
                } else {
                    (JobState::Unknown, None)
                }
            }
            Err(_) => (JobState::Unknown, None),
        }
    }
}
#[derive(Debug)]
enum ServiceActionError {
    Other(String),
}

impl std::fmt::Display for ServiceActionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Other(message) => f.write_str(message),
        }
    }
}

impl From<&str> for ServiceActionError {
    fn from(value: &str) -> Self {
        Self::Other(value.into())
    }
}

impl From<String> for ServiceActionError {
    fn from(value: String) -> Self {
        Self::Other(value)
    }
}

async fn service_action(
    cli: Option<&Cli>,
    action: &str,
    job: logic::JobState,
) -> Result<(), ServiceActionError> {
    // ADR 0034: the owning app registers and restarts its service with the bundled CLI.
    // No update journal, reservation or identity handshake is consulted.
    if let Some(owned) = owned_cli(cli) {
        clear_old_updater_leftovers(&owned.pacer_home).await;
        return owned
            .run_timeout(&["service", "install"], Duration::from_secs(150))
            .await
            .map(|_| ())
            .map_err(ServiceActionError::from);
    }
    if action == "install" {
        if job == logic::JobState::Foreign {
            return Err("The pacer service belongs to another pacer folder".into());
        }
        let cli = cli.ok_or("No located or bundled pacer CLI")?;
        return cli.run(&["service", "install"]).await.map(|_| ()).map_err(ServiceActionError::from);
    }
    #[cfg(target_os = "macos")]
    if !logic::may_manage_job(job, true) {
        return Err("Unable to confirm the pacer service".into());
    }
    #[cfg(target_os = "macos")]
    let output = manager_output("/bin/launchctl", &launchctl_args(action)?)
        .await
        .map_err(ServiceActionError::from)?;
    #[cfg(not(target_os = "macos"))]
    let output = {
        let job = if job == logic::JobState::Unknown {
            job_state(&pacer_home(), service_port()).await.0
        } else {
            job
        };
        if !logic::may_manage_job(job, false) {
            return Err("The pacer service belongs to another pacer folder".into());
        }
        if matches!(job, logic::JobState::NotLoaded | logic::JobState::Unknown) {
            if action == "restart" {
                return cli
                    .ok_or("Unable to find pacer")?
                    .run(&["service", "restart"])
                    .await
                    .map(|_| ())
                    .map_err(ServiceActionError::from);
            }
            let cli = cli.ok_or("Unable to find pacer")?;
            Command::new(&cli.binary)
                .arg("serve")
                .env("PATH", &cli.path)
                .env("PACER_HOME", &cli.pacer_home)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .map_err(|_| ServiceActionError::from("Unable to start pacer"))?;
            return Ok(());
        }
        manager_output(
            "systemctl",
            &[
                "--user".into(),
                if action == "restart" {
                    "restart"
                } else {
                    "start"
                }
                .into(),
                "pacer-serve.service".into(),
            ],
        )
        .await
        .map_err(ServiceActionError::from)?
    };
    if output.status.success() {
        Ok(())
    } else {
        Err("Service manager action failed".into())
    }
}

#[cfg(not(target_os = "macos"))]
fn os_prompt() -> Option<&'static str> {
    None
}

#[cfg(target_os = "macos")]
fn os_prompt() -> Option<&'static str> {
    // Only window metadata, never pixels or AX/Screen Recording permissions.
    // An unrelated consent window must not be attributed to pacer. Redacted names
    // are inconclusive; only positive matches are shown as OS approval.
    use std::ffi::{c_char, c_void};
    type CF = *const c_void;
    #[link(name = "CoreGraphics", kind = "framework")]
    extern "C" {
        fn CGWindowListCopyWindowInfo(options: u32, relative_to: u32) -> CF;
        static kCGWindowOwnerName: CF;
        static kCGWindowName: CF;
    }
    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        fn CFArrayGetCount(array: CF) -> isize;
        fn CFArrayGetValueAtIndex(array: CF, index: isize) -> CF;
        fn CFDictionaryGetValue(dictionary: CF, key: CF) -> CF;
        fn CFGetTypeID(value: CF) -> usize;
        fn CFStringGetTypeID() -> usize;
        fn CFStringGetCString(string: CF, buffer: *mut c_char, size: isize, encoding: u32) -> bool;
        fn CFRelease(value: CF);
    }
    unsafe fn string(value: CF) -> String {
        if value.is_null() || CFGetTypeID(value) != CFStringGetTypeID() {
            return String::new();
        }
        let mut buffer = [0u8; 4096];
        if !CFStringGetCString(
            value,
            buffer.as_mut_ptr().cast(),
            buffer.len() as isize,
            0x08000100,
        ) {
            return String::new();
        }
        std::ffi::CStr::from_ptr(buffer.as_ptr().cast())
            .to_string_lossy()
            .into_owned()
    }
    unsafe {
        let windows = CGWindowListCopyWindowInfo(1 | 16, 0); // on-screen, exclude desktop
        if windows.is_null() {
            return None;
        }
        let mut detected = None;
        for index in 0..CFArrayGetCount(windows) {
            let window = CFArrayGetValueAtIndex(windows, index);
            let owner = string(CFDictionaryGetValue(window, kCGWindowOwnerName));
            let title = string(CFDictionaryGetValue(window, kCGWindowName));
            if let Some(kind) = logic::approval_window(&owner, &title) {
                detected = Some(kind);
                // Never overlook a volume dialog behind another approval window.
                if kind == "volume" {
                    break;
                }
            }
        }
        CFRelease(windows);
        detected
    }
}

fn privacy_prompt() -> bool {
    os_prompt() == Some("volume")
}

pub async fn monitor_approvals(app: AppHandle) {
    let mut previous = None;
    loop {
        tokio::time::sleep(Duration::from_secs(1)).await;
        let prompt = os_prompt();
        if prompt != previous {
            desktop_log!("pacer approvals: visible OS dialog={prompt:?}");
            if prompt == Some("volume") {
                let path = app.state::<Shell>().waiting.lock().unwrap().clone();
                crate::diagnostic_recovery(&app, &logic::diagnosis("permission", path));
            } else if previous == Some("volume") {
                // Restore any ready webviews replaced while the OS dialog was open.
                app.state::<Shell>().expired.notify_one();
            }
            previous = prompt;
        }
        let message = match prompt {
            Some("notifications") => {
                "Allow pacer notifications in the macOS dialog to receive updates."
            }
            Some("login") => "Allow pacer in the macOS dialog to launch it at login.",
            _ => "",
        };
        let text = serde_json::to_string(message).unwrap();
        for label in ["main", "tray"] {
            if let Some(window) = app.get_webview_window(label) {
                let _ = window.eval(format!(r#"(() => {{
                    let banner = document.getElementById('pacer-os-approval');
                    if (!banner) {{ banner = document.createElement('p'); banner.id = 'pacer-os-approval';
                        banner.setAttribute('role', 'status'); document.body.prepend(banner); }}
                    banner.textContent = {text}; banner.hidden = !banner.textContent;
                }})()"#));
            }
        }
    }
}

#[cfg(test)]
mod native_identity_tests {
    use super::*;
    #[test]
    fn native_identity_has_no_page_instance_and_forwarding_overrides_it() {
        let native=native_headers("http://127.0.0.1:4317").unwrap();
        assert_eq!(native["x-pacer-client"],concat!("desktop/",env!("CARGO_PKG_VERSION")));
        assert!(!native.contains_key("x-pacer-client-instance"));
        let client=Client::builder().default_headers(native).build().unwrap();
        let forwarded=client.get("http://127.0.0.1:4317/v3/hello")
            .headers(crate::ipc_transport::app_headers("http://127.0.0.1:4317","page-id").unwrap()).build().unwrap();
        assert_eq!(forwarded.headers()["x-pacer-client"],"app");
        assert_eq!(forwarded.headers()["x-pacer-client-instance"],"page-id");
        let notification=client.post("http://127.0.0.1:4317/v3/ops/task.answer").header("x-pacer-client","app").build().unwrap();
        assert!(!notification.headers().contains_key("x-pacer-client-instance"));
    }
}

#[cfg(test)]
mod notifier_params_tests {
    use super::*;
    #[test]
    fn registration_and_heartbeat_carry_the_notifier_flag() {
        for notifier in [true, false] {
            let registration = registration_params(notifier, Some("authorized".into()), "banner".into());
            assert_eq!(registration["kind"], "desktop");
            assert_eq!(registration["notifier"], notifier);
            assert_eq!(registration["capture"], true);
            assert_eq!(registration["notification_permission"], "authorized");
            assert_eq!(registration["notification_alerts"], "banner");
            assert_eq!(
                heartbeat_params("client", notifier, Some("authorized".into()), "banner".into()),
                serde_json::json!({"client_id":"client","notifier":notifier,"notification_permission":"authorized","notification_alerts":"banner"})
            );
            // A None permission is omitted entirely (item 13): the service must not read
            // "unsupported" for an app macOS has not answered yet.
            let omitted = registration_params(notifier, None, "none".into());
            assert!(!omitted.get("notification_permission").is_some());
            let omitted_heartbeat = heartbeat_params("client", notifier, None, "none".into());
            assert!(!omitted_heartbeat.get("notification_permission").is_some());
        }
    }
}

#[cfg(test)]
mod event_identity_tests {
    use super::*;
    #[test]
    fn same_service_restart_keeps_identity_but_service_changes_do_not() {
        let home=Path::new("service-home");
        // The service's executable, which a restart of the same build keeps.
        let image=serde_json::json!(["pacer"]);
        let restarted=image.clone();
        let identity=event_identity("http://127.0.0.1:4317",home,"owner-a",&image,&Value::Null,&Value::Null);
        // Re-exchange after a restart uses the same token, registration and image.
                let bridge=crate::ipc_transport::Bridge::default();
        assert_eq!(bridge.reconcile_cursor(identity.clone(),10),10);
        bridge.cursor.lock().unwrap().seq=Some(15);
        assert_eq!(bridge.reconcile_cursor(event_identity("http://127.0.0.1:4317",home,"owner-a",&restarted,&Value::Null,&Value::Null),20),15);
        for changed in [
            event_identity("http://127.0.0.1:4318",home,"owner-a",&image,&Value::Null,&Value::Null),
            event_identity("http://127.0.0.1:4317",home,"owner-b",&image,&Value::Null,&Value::Null),
            event_identity("http://127.0.0.1:4317",home,"owner-a",&serde_json::json!(["other"]),&Value::Null,&Value::Null),
            event_identity("http://127.0.0.1:4317",home,"owner-a",&image,&serde_json::json!("new registration"),&Value::Null),
            event_identity("http://127.0.0.1:4317",home,"owner-a",&image,&Value::Null,&serde_json::json!("new hello")),
        ] {assert_ne!(identity,changed);}
    }
}

#[cfg(test)]
mod control_targeting_tests {
    use super::*;

    #[test]
    fn control_event_targets_only_the_desktop_that_owns_the_notify_request() {
        // The service sends recipients; this client must act only when its id is listed.
        let mine = serde_json::json!({"action":"notifications.request","recipients":["other","me"],"client_id":"other"});
        assert!(control_targets_client(&mine, "me"));
        assert!(!control_targets_client(&mine, "other-plus")); // no prefix match
        assert!(!control_targets_client(&mine, "them"));
        // A bare client_id also targets when present (backward-compatible shape).
        let bare = serde_json::json!({"action":"notifications.request","client_id":"only"});
        assert!(control_targets_client(&bare, "only"));
        assert!(!control_targets_client(&bare, "someone"));
        // No recipient list and no client_id means untargeted.
        let untargeted = serde_json::json!({"action":"notifications.request"});
        assert!(!control_targets_client(&untargeted, "me"));
    }
}
