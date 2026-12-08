//! In-app updates (ADR 0034): check the feed, download, verify the signature, replace
//! this bundle and relaunch.
//!
//! An update has no preconditions. Nothing here reads the service, running work, or any
//! file an earlier attempt left behind, and the update state lives in memory only. The
//! code that installs the next version ships in this one and cannot be fixed afterwards,
//! so keep this module small.
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tauri::{AppHandle, Emitter, Manager, WebviewWindow};
use tauri_plugin_updater::UpdaterExt;

const STABLE_FEED: &str =
    "https://raw.githubusercontent.com/lamtuanvu/pacer/desktop-updates/stable-2.json";
const NIGHTLY_FEED: &str =
    "https://raw.githubusercontent.com/lamtuanvu/pacer/desktop-updates/nightly-2.json";
const RELEASES: &str = "https://github.com/lamtuanvu/pacer/releases";
/// The updater public key. Builds without one cannot verify a release and never update.
const PUBLIC_KEY: Option<&str> = option_env!("PACER_OTA_PUBLIC_KEY");
/// A feed on this machine for the live harness. Honored only by fixture builds.
#[cfg(feature = "ota-fixture")]
const FIXTURE_FEED: Option<&str> = option_env!("PACER_UPDATE_FIXTURE_FEED");
#[cfg(not(feature = "ota-fixture"))]
const FIXTURE_FEED: Option<&str> = None;
pub const EVENT: &str = "app-update";
const FIRST_CHECK: Duration = Duration::from_secs(15);
const CHECK_EVERY: Duration = Duration::from_secs(6 * 60 * 60);
const AUTO_RETRY: Duration = Duration::from_secs(5 * 60);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Channel {
    #[default]
    Stable,
    Nightly,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Prefs {
    pub channel: Channel,
    /// Install found updates while the window is not in use.
    pub auto: bool,
}
impl Default for Prefs {
    fn default() -> Self {
        Self { channel: Channel::Stable, auto: true }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum FailureKind {
    /// The feed or the download could not be reached.
    Network,
    /// The download did not pass its signature check, or the package is malformed.
    Signature,
    /// This user cannot replace the bundle where it is installed.
    Permission,
    Other,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Failure {
    pub kind: FailureKind,
    pub message: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Phase {
    /// This build has no updater key (development build) or is not a macOS bundle.
    Unsupported,
    Idle,
    Checking,
    UpToDate,
    Available,
    Downloading,
    Installing,
    Failed,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct State {
    pub phase: Phase,
    pub current: String,
    /// The offered version: set from `available` onwards, and kept on a failed install.
    pub version: Option<String>,
    pub notes: Option<String>,
    pub received: u64,
    pub total: Option<u64>,
    pub failure: Option<Failure>,
    /// Milliseconds since the epoch of the last completed check.
    pub checked_at: Option<u64>,
    pub channel: Channel,
    pub auto: bool,
    /// Where "Download the latest version" goes.
    pub download_page: String,
}

pub fn feed(channel: Channel) -> &'static str {
    if let Some(feed) = FIXTURE_FEED {
        return feed;
    }
    match channel {
        Channel::Stable => STABLE_FEED,
        Channel::Nightly => NIGHTLY_FEED,
    }
}

/// The release page for a version, or the latest release when the version is unknown.
pub fn download_page(version: Option<&str>) -> String {
    match version.filter(|v| semver::Version::parse(v).is_ok()) {
        Some(version) => format!("{RELEASES}/tag/v{version}"),
        None => format!("{RELEASES}/latest"),
    }
}

pub fn classify(error: &tauri_plugin_updater::Error) -> Failure {
    use tauri_plugin_updater::Error;
    let kind = match error {
        Error::Network(_) | Error::Reqwest(_) | Error::ReleaseNotFound => FailureKind::Network,
        Error::Minisign(_)
        | Error::Base64(_)
        | Error::SignatureUtf8(_)
        | Error::SignedVersionMismatch { .. }
        | Error::MissingSignedVersion
        | Error::InvalidUpdaterFormat
        | Error::BinaryNotFoundInArchive => FailureKind::Signature,
        Error::Io(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {
            FailureKind::Permission
        }
        Error::AuthenticationFailed | Error::TempDirNotOnSameMountPoint => FailureKind::Permission,
        _ => FailureKind::Other,
    };
    Failure { kind, message: error.to_string() }
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

pub struct AppUpdate {
    state: Mutex<State>,
    /// One check or install at a time. A second request joins the running one.
    busy: AtomicBool,
    prefs_path: Option<PathBuf>,
}

impl AppUpdate {
    pub fn new(current: &str, supported: bool, prefs_path: Option<PathBuf>) -> Self {
        let prefs = prefs_path.as_deref().map(read_prefs).unwrap_or_default();
        Self {
            state: Mutex::new(State {
                phase: if supported { Phase::Idle } else { Phase::Unsupported },
                current: current.into(),
                version: None,
                notes: None,
                received: 0,
                total: None,
                failure: None,
                checked_at: None,
                channel: prefs.channel,
                auto: prefs.auto,
                download_page: download_page(None),
            }),
            busy: AtomicBool::new(false),
            prefs_path,
        }
    }
    pub fn state(&self) -> State {
        self.state.lock().unwrap().clone()
    }
    fn change(&self, edit: impl FnOnce(&mut State)) -> State {
        let mut state = self.state.lock().unwrap();
        edit(&mut state);
        state.download_page = download_page(state.version.as_deref());
        state.clone()
    }
    fn supported(&self) -> bool {
        self.state.lock().unwrap().phase != Phase::Unsupported
    }
    fn fail(&self, failure: Failure) -> State {
        self.change(|state| {
            state.phase = Phase::Failed;
            state.failure = Some(failure);
        })
    }
}

fn read_prefs(path: &Path) -> Prefs {
    std::fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

fn write_prefs(path: &Path, prefs: Prefs) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let staged = path.with_extension("json.tmp");
    std::fs::write(&staged, serde_json::to_vec(&prefs).unwrap())?;
    std::fs::rename(staged, path)
}

/// Whether this process can update itself: it has an updater key and runs from an app bundle.
pub fn supported() -> bool {
    PUBLIC_KEY.is_some() && cfg!(target_os = "macos") && bundle_of_current_exe().is_some()
}

/// `<bundle>.app` when this executable is `<bundle>.app/Contents/MacOS/<name>`.
pub fn bundle_of_current_exe() -> Option<PathBuf> {
    let executable = std::env::current_exe().ok()?;
    let bundle = executable.parent()?.parent()?.parent()?;
    (bundle.extension().is_some_and(|e| e == "app")).then(|| bundle.to_owned())
}

/// The updater plugin reads its configuration when the app is built, so the key and the
/// transport rule are set on the context before `tauri::Builder::build`.
pub fn configure(config: &mut tauri::Config) {
    let Some(key) = PUBLIC_KEY else { return };
    config.plugins.0.insert(
        "updater".into(),
        serde_json::json!({
            "pubkey": key,
            // Only a fixture build may read its feed over loopback HTTP.
            "dangerousInsecureTransportProtocol": FIXTURE_FEED.is_some(),
        }),
    );
}

pub fn plugin<R: tauri::Runtime>() -> Option<tauri::plugin::TauriPlugin<R, tauri_plugin_updater::Config>> {
    PUBLIC_KEY.map(|key| tauri_plugin_updater::Builder::new().pubkey(key).build())
}

fn emit(app: &AppHandle, state: &State) {
    let _ = app.emit(EVENT, state);
}

async fn find(app: &AppHandle, channel: Channel) -> Result<Option<tauri_plugin_updater::Update>, Failure> {
    let endpoint = feed(channel).parse().map_err(|_| Failure {
        kind: FailureKind::Other,
        message: "The update feed address is invalid".into(),
    })?;
    app.updater_builder()
        .endpoints(vec![endpoint])
        .and_then(|builder| builder.timeout(REQUEST_TIMEOUT).build())
        .map_err(|error| classify(&error))?
        .check()
        .await
        .map_err(|error| classify(&error))
}

/// Checks the feed. Returns the offered update when there is one.
async fn check(app: &AppHandle) -> Option<tauri_plugin_updater::Update> {
    let updates = app.state::<AppUpdate>();
    let channel = updates.state().channel;
    emit(app, &updates.change(|state| {
        state.phase = Phase::Checking;
        state.failure = None;
    }));
    match find(app, channel).await {
        Ok(Some(update)) => {
            emit(app, &updates.change(|state| {
                state.phase = Phase::Available;
                state.version = Some(update.version.clone());
                state.notes = update.body.clone();
                state.checked_at = Some(now_ms());
            }));
            Some(update)
        }
        Ok(None) => {
            emit(app, &updates.change(|state| {
                state.phase = Phase::UpToDate;
                state.version = None;
                state.notes = None;
                state.checked_at = Some(now_ms());
            }));
            None
        }
        Err(failure) => {
            desktop_log!("pacer update: check failed: {}", failure.message);
            emit(app, &updates.fail(failure));
            None
        }
    }
}

/// Downloads, verifies and installs `update`, then relaunches. Returns only on failure.
async fn install(app: &AppHandle, update: tauri_plugin_updater::Update) {
    let updates = app.state::<AppUpdate>();
    let version = update.version.clone();
    emit(app, &updates.change(|state| {
        state.phase = Phase::Downloading;
        state.version = Some(version.clone());
        state.received = 0;
        state.total = None;
        state.failure = None;
    }));
    let progress = app.clone();
    let mut reported = std::time::Instant::now();
    let downloaded = update
        .download(
            move |chunk, total| {
                let updates = progress.state::<AppUpdate>();
                let state = updates.change(|state| {
                    state.received += chunk as u64;
                    state.total = total;
                });
                if reported.elapsed() >= Duration::from_millis(250) {
                    reported = std::time::Instant::now();
                    emit(&progress, &state);
                }
            },
            || {},
        )
        .await;
    // `download` has verified the signature; an unverified package never reaches `install`.
    let bytes = match downloaded {
        Ok(bytes) => bytes,
        Err(error) => {
            desktop_log!("pacer update: download of {version} failed: {error}");
            emit(app, &updates.fail(classify(&error)));
            return;
        }
    };
    emit(app, &updates.change(|state| state.phase = Phase::Installing));
    crate::client::pause_work_for_update().await;
    let installed = tauri::async_runtime::spawn_blocking(move || update.install(bytes)).await;
    match installed {
        Ok(Ok(())) => {
            desktop_log!("pacer update: installed {version}; relaunching");
            crate::relaunch_replaced_bundle(app);
        }
        Ok(Err(error)) => {
            desktop_log!("pacer update: install of {version} failed: {error}");
            emit(app, &updates.fail(classify(&error)));
        }
        Err(error) => {
            desktop_log!("pacer update: install of {version} stopped: {error}");
            emit(app, &updates.fail(Failure { kind: FailureKind::Other, message: error.to_string() }));
        }
    }
}

/// Runs one check, and the install when `then_install` and an update is offered.
/// A request that arrives while another runs is dropped; the running one reports progress.
fn start(app: &AppHandle, then_install: impl Fn(&AppHandle) -> bool + Send + 'static) {
    let updates = app.state::<AppUpdate>();
    if !updates.supported() || updates.busy.swap(true, Ordering::SeqCst) {
        return;
    }
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        if let Some(update) = check(&app).await {
            if then_install(&app) {
                install(&app, update).await;
            }
        }
        app.state::<AppUpdate>().busy.store(false, Ordering::SeqCst);
    });
}

/// An automatic install must not restart the app under the user's hands.
fn window_in_use(app: &AppHandle) -> bool {
    app.get_webview_window("main").is_some_and(|window| {
        window.is_visible().unwrap_or(false) && window.is_focused().unwrap_or(false)
    })
}

fn automatic(app: &AppHandle) -> bool {
    app.state::<AppUpdate>().state().auto && !window_in_use(app) && !crate::maintenance_launch(app)
}

/// Checks shortly after launch and then every six hours. While an update is on offer it
/// looks again every five minutes for a moment when the window is not in use.
pub fn watch(app: AppHandle) {
    if !app.state::<AppUpdate>().supported() {
        return;
    }
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(FIRST_CHECK).await;
        let mut since_check = CHECK_EVERY;
        loop {
            let pending = app.state::<AppUpdate>().state().phase == Phase::Available;
            if since_check >= CHECK_EVERY || (pending && automatic(&app)) {
                since_check = Duration::ZERO;
                start(&app, automatic);
            }
            tokio::time::sleep(AUTO_RETRY).await;
            since_check += AUTO_RETRY;
        }
    });
}

fn caller(window: &WebviewWindow, app: &AppHandle) -> Result<(), String> {
    match window.label() {
        "main" => crate::authorized(window, app),
        "tray" => crate::authorized_tray(window, app),
        _ => Err("Unknown caller".into()),
    }
}

#[tauri::command]
pub fn app_update_state(window: WebviewWindow, app: AppHandle) -> Result<State, String> {
    caller(&window, &app)?;
    Ok(app.state::<AppUpdate>().state())
}

#[tauri::command]
pub fn app_update_check(window: WebviewWindow, app: AppHandle) -> Result<State, String> {
    caller(&window, &app)?;
    start(&app, |_| false);
    Ok(app.state::<AppUpdate>().state())
}

/// The user asked for the update: check again and install whatever is offered. Never refused.
#[tauri::command]
pub fn app_update_install(window: WebviewWindow, app: AppHandle) -> Result<State, String> {
    caller(&window, &app)?;
    start(&app, |_| true);
    Ok(app.state::<AppUpdate>().state())
}

#[tauri::command]
pub fn app_update_configure(
    window: WebviewWindow,
    app: AppHandle,
    channel: Option<Channel>,
    auto: Option<bool>,
) -> Result<State, String> {
    crate::authorized(&window, &app)?;
    let updates = app.state::<AppUpdate>();
    let before = updates.state();
    let state = updates.change(|state| {
        state.channel = channel.unwrap_or(state.channel);
        state.auto = auto.unwrap_or(state.auto);
    });
    if let Some(path) = &updates.prefs_path {
        write_prefs(path, Prefs { channel: state.channel, auto: state.auto })
            .map_err(|error| format!("Unable to save update settings: {error}"))?;
    }
    emit(&app, &state);
    if state.channel != before.channel {
        start(&app, |_| false);
    }
    Ok(state)
}

/// Opens the release page for the offered version in the browser: the way out when the
/// app cannot replace itself.
#[tauri::command]
pub fn app_update_download_page(window: WebviewWindow, app: AppHandle) -> Result<(), String> {
    caller(&window, &app)?;
    let page = app.state::<AppUpdate>().state().download_page;
    crate::open_external(&page.parse().map_err(|_| "Invalid release address")?);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_channel_reads_its_own_second_generation_feed() {
        assert!(feed(Channel::Stable).ends_with("/desktop-updates/stable-2.json"));
        assert!(feed(Channel::Nightly).ends_with("/desktop-updates/nightly-2.json"));
        assert!(feed(Channel::Stable).starts_with("https://"));
    }

    #[test]
    fn download_page_names_a_valid_version_and_falls_back_to_latest() {
        assert_eq!(download_page(Some("1.2.3")), format!("{RELEASES}/tag/v1.2.3"));
        assert_eq!(
            download_page(Some("1.3.0-nightly.202612080000")),
            format!("{RELEASES}/tag/v1.3.0-nightly.202612080000")
        );
        assert_eq!(download_page(Some("../x")), format!("{RELEASES}/latest"));
        assert_eq!(download_page(None), format!("{RELEASES}/latest"));
    }

    #[test]
    fn failures_are_sorted_into_what_the_user_can_do_about_them() {
        use tauri_plugin_updater::Error;
        let denied = Error::Io(std::io::Error::from(std::io::ErrorKind::PermissionDenied));
        assert_eq!(classify(&denied).kind, FailureKind::Permission);
        assert_eq!(classify(&Error::Network("down".into())).kind, FailureKind::Network);
        assert_eq!(classify(&Error::ReleaseNotFound).kind, FailureKind::Network);
        assert_eq!(classify(&Error::BinaryNotFoundInArchive).kind, FailureKind::Signature);
        assert_eq!(classify(&Error::EmptyEndpoints).kind, FailureKind::Other);
        let other = Error::Io(std::io::Error::from(std::io::ErrorKind::NotFound));
        assert_eq!(classify(&other).kind, FailureKind::Other);
    }

    #[test]
    fn a_development_build_reports_unsupported_and_keeps_its_version() {
        let updates = AppUpdate::new("1.0.0", false, None);
        let state = updates.state();
        assert_eq!(state.phase, Phase::Unsupported);
        assert_eq!(state.current, "1.0.0");
        assert!(!updates.supported());
    }

    #[test]
    fn a_failure_keeps_the_offered_version_and_points_at_its_release() {
        let updates = AppUpdate::new("1.0.0", true, None);
        updates.change(|state| {
            state.phase = Phase::Downloading;
            state.version = Some("1.1.0".into());
        });
        let state = updates.fail(Failure { kind: FailureKind::Network, message: "down".into() });
        assert_eq!(state.phase, Phase::Failed);
        assert_eq!(state.version.as_deref(), Some("1.1.0"));
        assert_eq!(state.download_page, format!("{RELEASES}/tag/v1.1.0"));
        assert_eq!(state.failure.unwrap().kind, FailureKind::Network);
    }

    #[test]
    fn preferences_default_to_stable_and_automatic_and_survive_a_restart() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("nested/updates.json");
        assert_eq!(read_prefs(&path), Prefs::default());
        assert!(Prefs::default().auto);
        write_prefs(&path, Prefs { channel: Channel::Nightly, auto: false }).unwrap();
        let updates = AppUpdate::new("1.0.0", true, Some(path.clone()));
        assert_eq!(updates.state().channel, Channel::Nightly);
        assert!(!updates.state().auto);
        std::fs::write(&path, b"not json").unwrap();
        assert_eq!(read_prefs(&path), Prefs::default());
    }

    #[test]
    fn state_serializes_with_the_names_the_app_reads() {
        let value = serde_json::to_value(AppUpdate::new("1.0.0", true, None).state()).unwrap();
        assert_eq!(value["phase"], "idle");
        assert_eq!(value["channel"], "stable");
        assert_eq!(value["auto"], true);
        assert_eq!(value["checkedAt"], serde_json::Value::Null);
        assert_eq!(value["downloadPage"], format!("{RELEASES}/latest"));
    }
}
