//! In-app updates (ADR 0034): check the feed, download, verify the signature, replace
//! this bundle and relaunch.
//!
//! An update has no preconditions. Nothing here reads the service, running work, or any
//! file an earlier attempt left behind, and the update state lives in memory only. The
//! code that installs the next version ships in this one and cannot be fixed afterwards,
//! so keep this module small.
use serde::{Deserialize, Serialize};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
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
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
/// A check after the owner's `service install` failed runs at most this often.
const FAILURE_CHECK_EVERY: Duration = Duration::from_secs(5 * 60);

/// How long each step may take. Tests shorten them.
#[derive(Clone, Copy, Debug)]
pub struct Timing {
    pub first_check: Duration,
    pub check_every: Duration,
    pub auto_retry: Duration,
    /// A download that receives no bytes for this long fails as a network failure.
    pub stall: Duration,
    /// No download runs longer than this.
    pub download_cap: Duration,
    /// How often an install waiting for an old helper's launch looks again.
    pub maintenance_poll: Duration,
    /// An install and its relaunch wait for maintenance at most this long together, whatever
    /// started it, once the old transaction that set it is gone; then they go on.
    pub maintenance_limit: Duration,
    /// While that transaction still looks alive the wait goes on, but never past this.
    pub maintenance_hard_limit: Duration,
    /// With automatic installs on, a failed update is tried again at least this long after each
    /// failure, once per entry; then the regular check takes over. The wait is counted in
    /// `auto_retry` ticks from the first tick that sees the failure, so a retry can come up to
    /// one tick later than the entry says.
    pub failure_retry: [Duration; 2],
}
impl Default for Timing {
    fn default() -> Self {
        Self {
            first_check: Duration::from_secs(15),
            check_every: Duration::from_secs(6 * 60 * 60),
            auto_retry: Duration::from_secs(5 * 60),
            stall: Duration::from_secs(60),
            download_cap: Duration::from_secs(30 * 60),
            maintenance_poll: Duration::from_secs(1),
            maintenance_limit: crate::logic::LAUNCH_MAINTENANCE_LIMIT,
            maintenance_hard_limit: crate::logic::MAINTENANCE_HARD_LIMIT,
            failure_retry: [Duration::from_secs(5 * 60), Duration::from_secs(30 * 60)],
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Channel {
    #[default]
    Stable,
    Nightly,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Prefs {
    /// Install found updates while the window is not in use.
    pub auto: bool,
}
impl Default for Prefs {
    fn default() -> Self {
        Self { auto: true }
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

/// Why an otherwise updatable app cannot replace itself where it runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Location {
    /// macOS runs the app from a randomized read-only copy (Gatekeeper app translocation)
    /// because it was opened where it was downloaded.
    Translocated,
    /// The app's folder is on a read-only volume, such as a mounted disk image.
    ReadOnly,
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
    /// The `update_channel` the last check used (ADR 0028). The setting is pacer's.
    pub channel: Channel,
    pub auto: bool,
    /// Where "Download the latest version" goes.
    pub download_page: String,
    /// Set, with phase `unsupported`, when the app runs from a place it cannot replace.
    pub location: Option<Location>,
}

/// The feeds a check reads. Nightly installs take the newer of stable and nightly.
/// A fixture build reads the same two file names under its loopback base address.
pub fn feeds(channel: Channel) -> Vec<String> {
    let files: &[&str] = match channel {
        Channel::Stable => &[STABLE_FEED],
        Channel::Nightly => &[STABLE_FEED, NIGHTLY_FEED],
    };
    files
        .iter()
        .map(|feed| match FIXTURE_FEED {
            Some(base) => format!("{}/{}", base.trim_end_matches('/'), feed.rsplit('/').next().unwrap_or(feed)),
            None => (*feed).to_owned(),
        })
        .collect()
}

/// The channel in `pacer config get update_channel --json`.
pub fn parse_channel(reply: &str) -> Option<Channel> {
    let reply: serde_json::Value = serde_json::from_str(reply).ok()?;
    match reply["value"].as_str()? {
        "stable" => Some(Channel::Stable),
        "nightly" => Some(Channel::Nightly),
        _ => None,
    }
}

/// What the active strategy's text says, by the rule of src/update/channel.ts
/// (`/^update_channel:[ \t]*(["']?)nightly\1[ \t]*(?:#.*)?$/m`), and the same for stable.
/// `None` when it says neither: a damaged file must not move a nightly install.
fn channel_in_text(text: &str) -> Option<Channel> {
    let blank = |c: char| c == ' ' || c == '\t';
    let says = |channel: &str| {
        text.split(['\n', '\r', '\u{2028}', '\u{2029}']).any(|line| {
            let Some(rest) = line.strip_prefix("update_channel:") else {
                return false;
            };
            let rest = rest.trim_start_matches(blank);
            ["", "\"", "'"].iter().any(|quote| {
                rest.strip_prefix(&format!("{quote}{channel}{quote}")).is_some_and(|tail| {
                    let tail = tail.trim_start_matches(blank);
                    tail.is_empty() || tail.starts_with('#')
                })
            })
        })
    };
    if says("nightly") {
        Some(Channel::Nightly)
    } else {
        says("stable").then_some(Channel::Stable)
    }
}

/// Reads the active strategy file as `activeStrategyText` does, without validating it.
fn channel_in_file(pacer_home: &Path) -> Option<Channel> {
    let active = std::fs::read_to_string(pacer_home.join("active")).unwrap_or_default();
    let active = active.trim();
    let named = !active.is_empty()
        && active.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
    let path = if named {
        pacer_home.join("strategies").join(format!("{active}.yaml"))
    } else {
        pacer_home.join("strategy.yaml")
    };
    channel_in_text(&String::from_utf8_lossy(&std::fs::read(path).ok()?))
}

/// The channel to check: the config command's answer, else what the strategy file says,
/// else the last one this run used (stable at first).
fn effective_channel(config_reply: Option<&str>, pacer_home: &Path, last: Channel) -> Channel {
    config_reply
        .and_then(parse_channel)
        .or_else(|| channel_in_file(pacer_home))
        .unwrap_or(last)
}

/// The highest offer newer than `current` across the feeds that answered. A feed that
/// failed does not hide another's update; the check fails only when every feed failed.
pub fn pick<T>(
    current: &str,
    results: Vec<Result<Option<T>, Failure>>,
    version: impl Fn(&T) -> &str,
) -> Result<Option<T>, Failure> {
    let current = semver::Version::parse(current).ok();
    let mut best: Option<(semver::Version, T)> = None;
    let mut failed = None;
    let mut answered = false;
    for result in results {
        match result {
            Err(failure) => {
                failed.get_or_insert(failure);
            }
            Ok(offer) => {
                answered = true;
                let Some(offer) = offer else { continue };
                let Ok(offered) = semver::Version::parse(version(&offer)) else { continue };
                // Never a downgrade, and never the installed version again.
                if current.as_ref().is_some_and(|current| offered <= *current) {
                    continue;
                }
                if best.as_ref().is_none_or(|(highest, _)| offered > *highest) {
                    best = Some((offered, offer));
                }
            }
        }
    }
    match failed {
        Some(failure) if !answered => Err(failure),
        _ => Ok(best.map(|(_, offer)| offer)),
    }
}

/// The release page for a version, or the latest release when the version is unknown.
pub fn download_page(version: Option<&str>) -> String {
    match version.filter(|v| semver::Version::parse(v).is_ok()) {
        Some(version) => format!("{RELEASES}/tag/v{version}"),
        None => format!("{RELEASES}/latest"),
    }
}

/// A read-only filesystem: errno EROFS.
const EROFS: i32 = 30;

/// Whether an I/O error says this folder cannot be written: no permission, or a
/// read-only volume (a disk image, or Gatekeeper's translocated copy).
fn read_only(error: &std::io::Error) -> bool {
    matches!(error.kind(), std::io::ErrorKind::PermissionDenied | std::io::ErrorKind::ReadOnlyFilesystem)
        || error.raw_os_error() == Some(EROFS)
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
        Error::Io(error) if read_only(error) => FailureKind::Permission,
        Error::AuthenticationFailed | Error::TempDirNotOnSameMountPoint => FailureKind::Permission,
        _ => FailureKind::Other,
    };
    Failure { kind, message: error.to_string() }
}

/// Where `bundle` runs from, when that place cannot be replaced. `writable` asks whether
/// the folder holding the bundle can be written (`access(2)` with `W_OK`).
pub fn location_of(bundle: &Path, writable: impl Fn(&Path) -> std::io::Result<()>) -> Option<Location> {
    if bundle.components().any(|part| part.as_os_str() == "AppTranslocation") {
        return Some(Location::Translocated);
    }
    let folder = bundle.parent()?;
    match writable(folder) {
        Err(error) if error.kind() == std::io::ErrorKind::ReadOnlyFilesystem || error.raw_os_error() == Some(EROFS) => {
            Some(Location::ReadOnly)
        }
        _ => None,
    }
}

/// Where this app runs from, when it cannot replace itself there.
pub fn location() -> Option<Location> {
    let bundle = bundle_of_current_exe()?;
    location_of(&bundle, |folder| {
        use std::os::unix::ffi::OsStrExt;
        extern "C" {
            fn access(path: *const std::os::raw::c_char, mode: i32) -> i32;
        }
        const W_OK: i32 = 2;
        let path = std::ffi::CString::new(folder.as_os_str().as_bytes())
            .map_err(|_| std::io::Error::from(std::io::ErrorKind::InvalidInput))?;
        // SAFETY: `path` is a valid NUL-terminated string for the duration of the call.
        if unsafe { access(path.as_ptr(), W_OK) } == 0 {
            Ok(())
        } else {
            Err(std::io::Error::last_os_error())
        }
    })
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

pub struct AppUpdate {
    state: Mutex<State>,
    /// One check or install at a time. A second request joins the running one.
    busy: AtomicBool,
    /// The user asked for an install while another check or install ran: the running
    /// flow installs what it finds, or runs again for it. A user's request is never dropped.
    install_requested: AtomicBool,
    /// When this run's install step began: the install and the relaunch share one maintenance
    /// deadline counted from here.
    installing_since: Mutex<Option<std::time::Instant>>,
    prefs_path: Option<PathBuf>,
    timing: Timing,
    /// When the last check after a failed service install ran.
    failure_check: Mutex<Option<std::time::Instant>>,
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
                channel: Channel::default(),
                auto: prefs.auto,
                download_page: download_page(None),
                location: None,
            }),
            busy: AtomicBool::new(false),
            install_requested: AtomicBool::new(false),
            installing_since: Mutex::new(None),
            prefs_path,
            timing: Timing::default(),
            failure_check: Mutex::new(None),
        }
    }
    /// An app that runs from a place it cannot replace offers only the download.
    pub fn at(self, location: Option<Location>) -> Self {
        if location.is_some() {
            self.change(|state| {
                state.phase = Phase::Unsupported;
                state.location = location;
            });
        }
        self
    }
    #[cfg(test)]
    fn with_timing(mut self, timing: Timing) -> Self {
        self.timing = timing;
        self
    }
    /// A panic elsewhere never leaves the update state unreadable.
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }
    pub fn state(&self) -> State {
        self.lock().clone()
    }
    fn change(&self, edit: impl FnOnce(&mut State)) -> State {
        let mut state = self.lock();
        edit(&mut state);
        state.download_page = download_page(state.version.as_deref());
        state.clone()
    }
    fn supported(&self) -> bool {
        self.lock().phase != Phase::Unsupported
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

/// The updater plugin's configuration. A release must carry its version in its signed
/// comment (`requireSignedVersion`), as the old helper required: a feed cannot pair a
/// higher version with an older signed package.
fn updater_config(key: &str, insecure_transport: bool) -> serde_json::Value {
    serde_json::json!({
        "pubkey": key,
        "requireSignedVersion": true,
        // Only a fixture build may read its feed over loopback HTTP.
        "dangerousInsecureTransportProtocol": insecure_transport,
    })
}

/// The updater plugin reads its configuration when the app is built, so the key and the
/// transport rule are set on the context before `tauri::Builder::build`.
pub fn configure(config: &mut tauri::Config) {
    let Some(key) = PUBLIC_KEY else { return };
    config.plugins.0.insert("updater".into(), updater_config(key, FIXTURE_FEED.is_some()));
}

pub fn plugin<R: tauri::Runtime>() -> Option<tauri::plugin::TauriPlugin<R, tauri_plugin_updater::Config>> {
    PUBLIC_KEY.map(|key| tauri_plugin_updater::Builder::new().pubkey(key).build())
}

pub type Task<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;
pub type Progress<'a> = Box<dyn FnMut(usize, Option<u64>) + Send + 'a>;

/// Everything the update flow needs from the app and the network. The app's is
/// `TauriHost`; tests drive the flow with a fake one.
pub trait Host: Send + Sync + 'static {
    type Offer: Send + Sync + 'static;
    fn updates(&self) -> &AppUpdate;
    /// Tells every window and the tray about a new state.
    fn emit(&self, state: &State);
    fn spawn(&self, task: Task<'static, ()>);
    /// `pacer config get update_channel --json`, when the CLI answers.
    fn channel_reply(&self) -> Task<'_, Option<String>>;
    fn pacer_home(&self) -> PathBuf;
    fn find(&self, feed: String) -> Task<'_, Result<Option<Self::Offer>, Failure>>;
    /// The offer's version and release notes.
    fn describe(offer: &Self::Offer) -> (String, Option<String>);
    /// Downloads the package and verifies its signature.
    fn download<'a>(&'a self, offer: &'a Self::Offer, progress: Progress<'a>) -> Task<'a, Result<Vec<u8>, Failure>>;
    /// Replaces the bundle with a verified package.
    fn install(&self, offer: Self::Offer, bytes: Vec<u8>) -> Task<'_, Result<(), Failure>>;
    fn pause_work(&self) -> Task<'_, ()>;
    fn resume_work(&self) -> Task<'_, ()>;
    /// Restarts into the replaced bundle.
    fn relaunch(&self);
    fn window_in_use(&self) -> bool;
    /// An old version's update helper launched this process and is still verifying it.
    fn maintenance(&self) -> bool;
    /// Whatever set maintenance (the old helper, or the connection of the old service's
    /// transaction) is still there.
    fn maintenance_owner_alive(&self) -> bool;
    /// The maintenance wait timed out: end maintenance, so the update's relaunch runs.
    fn abandon_maintenance(&self);
}

/// What started a run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Want {
    /// Check only.
    Check,
    /// The user asked for the update: check and install whatever is offered.
    Install,
    /// The timer: install only when automatic installs are on and nobody is using the window.
    Automatic,
}

fn emit_change<H: Host>(host: &H, edit: impl FnOnce(&mut State)) {
    host.emit(&host.updates().change(edit));
}

/// Checks the channel's feeds. Returns the offered update when there is one.
async fn check<H: Host>(host: &H) -> Option<H::Offer> {
    let updates = host.updates();
    emit_change(host, |state| {
        state.phase = Phase::Checking;
        state.failure = None;
    });
    let reply = host.channel_reply().await;
    let channel = effective_channel(reply.as_deref(), &host.pacer_home(), updates.state().channel);
    updates.change(|state| state.channel = channel);
    let mut results = Vec::new();
    for feed in feeds(channel) {
        let result = host.find(feed.clone()).await;
        if let Err(failure) = &result {
            desktop_log!("pacer update: feed {feed} failed: {}", failure.message);
        }
        results.push(result);
    }
    let current = updates.state().current;
    let offers = results
        .into_iter()
        .map(|result| result.map(|offer| offer.map(|offer| (H::describe(&offer), offer))))
        .collect();
    match pick(&current, offers, |((version, _), _)| version.as_str()) {
        Ok(Some(((version, notes), offer))) => {
            desktop_log!("pacer update: {version} offered on the {channel:?} channel");
            emit_change(host, |state| {
                state.phase = Phase::Available;
                state.version = Some(version);
                state.notes = notes;
                state.checked_at = Some(now_ms());
            });
            Some(offer)
        }
        Ok(None) => {
            emit_change(host, |state| {
                state.phase = Phase::UpToDate;
                state.version = None;
                state.notes = None;
                state.checked_at = Some(now_ms());
            });
            None
        }
        Err(failure) => {
            desktop_log!("pacer update: check failed: {}", failure.message);
            host.emit(&updates.fail(failure));
            None
        }
    }
}

/// Resolves when no bytes arrived for `stall`; each `notify` restarts the wait.
async fn stalled(notify: &tokio::sync::Notify, stall: Duration) {
    while tokio::time::timeout(stall, notify.notified()).await.is_ok() {}
}

/// Downloads with a stall limit and an overall limit.
async fn download<H: Host>(host: &H, offer: &H::Offer) -> Result<Vec<u8>, Failure> {
    let timing = host.updates().timing;
    let notify = Arc::new(tokio::sync::Notify::new());
    let arrived = notify.clone();
    let mut reported = std::time::Instant::now();
    let progress: Progress<'_> = Box::new(move |chunk, total| {
        arrived.notify_one();
        let state = host.updates().change(|state| {
            state.received += chunk as u64;
            state.total = total;
        });
        if reported.elapsed() >= Duration::from_millis(250) {
            reported = std::time::Instant::now();
            host.emit(&state);
        }
    });
    let network = |message: &str| Failure { kind: FailureKind::Network, message: message.into() };
    let bounded = async {
        tokio::select! {
            result = host.download(offer, progress) => result,
            () = stalled(&notify, timing.stall) => Err(network("The download stopped receiving data")),
        }
    };
    tokio::time::timeout(timing.download_cap, bounded)
        .await
        .unwrap_or_else(|_| Err(network("The download took too long")))
}

/// Downloads, verifies and installs `offer`, then relaunches. Returns only on failure.
async fn install<H: Host>(host: &H, offer: H::Offer) {
    let updates = host.updates();
    let (version, _) = H::describe(&offer);
    emit_change(host, |state| {
        state.phase = Phase::Downloading;
        state.version = Some(version.clone());
        state.received = 0;
        state.total = None;
        state.failure = None;
    });
    // The download verifies the signature; an unverified package never reaches `install`.
    let bytes = match download(host, &offer).await {
        Ok(bytes) => bytes,
        Err(failure) => {
            desktop_log!("pacer update: download of {version} failed: {}", failure.message);
            host.emit(&updates.fail(failure));
            return;
        }
    };
    emit_change(host, |state| state.phase = Phase::Installing);
    let started = std::time::Instant::now();
    *updates.installing_since.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(started);
    // An old version's helper is still verifying this launch, or the service asked for
    // maintenance: do not swap the bundle under it. The wait is bounded whatever set
    // maintenance, so a helper or adoption that never says `resume` cannot hold the update.
    // At the deadline the app takes its process back: maintenance ends here, so the relaunch
    // neither waits again nor is dropped at exit.
    if host.maintenance() {
        desktop_log!("pacer update: waiting for the previous version's update to finish");
        if !wait_out_maintenance(host, started).await {
            desktop_log!("pacer update: maintenance did not end in time; installing {version} anyway");
            host.abandon_maintenance();
        }
    }
    host.pause_work().await;
    match host.install(offer, bytes).await {
        Ok(()) => {
            desktop_log!("pacer update: installed {version}; relaunching");
            host.relaunch();
        }
        Err(failure) => {
            desktop_log!("pacer update: install of {version} failed: {}", failure.message);
            host.emit(&updates.fail(failure));
            host.resume_work().await;
        }
    }
}

/// Waits while `maintenance()` holds, counted from `started`: past `maintenance_limit` once
/// whatever set it is gone, and never past `maintenance_hard_limit`. Returns whether
/// maintenance ended by itself; `false` means the deadline passed and the caller goes on.
pub async fn wait_out_maintenance<H: Host>(host: &H, started: std::time::Instant) -> bool {
    let timing = host.updates().timing;
    while host.maintenance() {
        if crate::logic::maintenance_wait_over_within(
            started.elapsed(),
            host.maintenance_owner_alive(),
            timing.maintenance_limit,
            timing.maintenance_hard_limit,
        ) {
            return false;
        }
        tokio::time::sleep(timing.maintenance_poll).await;
    }
    true
}

/// When the current run's install step began, if it did.
pub fn installing_since(updates: &AppUpdate) -> Option<std::time::Instant> {
    *updates.installing_since.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Holds `busy` for one run. However the run ends, including a panic or a cancelled task,
/// dropping it clears `busy`, and a run that did not finish leaves a failure with a way out
/// instead of a step that never ends.
struct Busy<H: Host> {
    host: Arc<H>,
    finished: bool,
}
impl<H: Host> Drop for Busy<H> {
    fn drop(&mut self) {
        let updates = self.host.updates();
        if !self.finished
            && matches!(updates.state().phase, Phase::Checking | Phase::Downloading | Phase::Installing)
        {
            desktop_log!("pacer update: the update stopped before it finished");
            let state = updates.fail(Failure {
                kind: FailureKind::Other,
                message: "The update stopped before it finished".into(),
            });
            self.host.emit(&state);
        }
        updates.busy.store(false, Ordering::SeqCst);
    }
}

/// One check, then the install when it is wanted.
async fn once<H: Host>(host: &H, want: Want) {
    let updates = host.updates();
    if want == Want::Install {
        // This run honors the request.
        updates.install_requested.store(false, Ordering::SeqCst);
    }
    let offer = check(host).await;
    // A request that arrived during the check is answered by this check.
    let requested = updates.install_requested.swap(false, Ordering::SeqCst);
    let Some(offer) = offer else { return };
    if want == Want::Install || requested || (want == Want::Automatic && automatic(host)) {
        install(host, offer).await;
    }
}

/// Runs one check, and the install when wanted. A request while another run is going is
/// joined to it: an install request is recorded, and the running flow installs or runs again.
pub fn start<H: Host>(host: &Arc<H>, want: Want) {
    let updates = host.updates();
    if !updates.supported() {
        return;
    }
    if want == Want::Install {
        updates.install_requested.store(true, Ordering::SeqCst);
    }
    if updates.busy.swap(true, Ordering::SeqCst) {
        return;
    }
    let runner = host.clone();
    host.spawn(Box::pin(async move {
        let mut want = want;
        loop {
            let mut busy = Busy { host: runner.clone(), finished: false };
            once(&*runner, want).await;
            busy.finished = true;
            drop(busy);
            // An install request that arrived after this run's check: run again for it,
            // unless another run already took it.
            let updates = runner.updates();
            if !updates.install_requested.load(Ordering::SeqCst) || updates.busy.swap(true, Ordering::SeqCst) {
                return;
            }
            want = Want::Install;
        }
    }));
}

fn automatic<H: Host>(host: &H) -> bool {
    host.updates().state().auto && !host.window_in_use() && !host.maintenance()
}

/// Checks shortly after launch and then every six hours. While an update is on offer it
/// looks again every five minutes for a moment when the window is not in use. With
/// automatic installs on, a failed update is tried again after five, then thirty minutes.
pub fn watch<H: Host>(host: Arc<H>) {
    if !host.updates().supported() {
        return;
    }
    let runner = host.clone();
    host.spawn(Box::pin(async move {
        let timing = runner.updates().timing;
        tokio::time::sleep(timing.first_check).await;
        let mut since_check = timing.check_every;
        // Retries made for the current run of failures, and the time since the last attempt.
        let mut retries = 0usize;
        let mut since_failure = Duration::ZERO;
        loop {
            let state = runner.updates().state();
            let pending = state.phase == Phase::Available;
            let failed = state.phase == Phase::Failed
                && state.failure.as_ref().is_some_and(|failure| failure.kind != FailureKind::Permission);
            if !failed && !matches!(state.phase, Phase::Checking | Phase::Downloading | Phase::Installing) {
                retries = 0;
                since_failure = Duration::ZERO;
            }
            let retry = failed
                && state.auto
                && timing.failure_retry.get(retries).is_some_and(|after| since_failure >= *after);
            if since_check >= timing.check_every || (pending && automatic(&*runner)) || retry {
                if retry {
                    desktop_log!("pacer update: trying the failed update again");
                    retries += 1;
                }
                since_failure = Duration::ZERO;
                since_check = Duration::ZERO;
                start(&runner, Want::Automatic);
            }
            tokio::time::sleep(timing.auto_retry).await;
            since_check += timing.auto_retry;
            if failed {
                since_failure += timing.auto_retry;
            }
        }
    }));
}

/// The owner's `service install` failed. A newer release may fix the service, so check now
/// instead of waiting for the timer; an offer then shows on the failure page.
pub fn check_after_service_failure<H: Host>(host: &Arc<H>) {
    let updates = host.updates();
    {
        let mut last = updates.failure_check.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if last.is_some_and(|at| at.elapsed() < FAILURE_CHECK_EVERY) {
            return;
        }
        *last = Some(std::time::Instant::now());
    }
    desktop_log!("pacer update: the service did not install; checking for a newer release");
    start(host, Want::Automatic);
}

/// The desktop app as the update flow's host.
pub struct TauriHost(pub AppHandle);

impl Host for TauriHost {
    type Offer = tauri_plugin_updater::Update;
    fn updates(&self) -> &AppUpdate {
        self.0.state::<AppUpdate>().inner()
    }
    fn emit(&self, state: &State) {
        let _ = self.0.emit(EVENT, state);
        crate::refresh_tray_update(&self.0);
        crate::render_app_update(&self.0);
    }
    fn spawn(&self, task: Task<'static, ()>) {
        tauri::async_runtime::spawn(task);
    }
    fn channel_reply(&self) -> Task<'_, Option<String>> {
        Box::pin(crate::client::read_update_channel_setting())
    }
    fn pacer_home(&self) -> PathBuf {
        crate::client::pacer_home()
    }
    fn find(&self, feed: String) -> Task<'_, Result<Option<Self::Offer>, Failure>> {
        Box::pin(async move {
            let endpoint = feed.parse().map_err(|_| Failure {
                kind: FailureKind::Other,
                message: "The update feed address is invalid".into(),
            })?;
            self.0
                .updater_builder()
                .endpoints(vec![endpoint])
                .and_then(|builder| builder.timeout(REQUEST_TIMEOUT).build())
                .map_err(|error| classify(&error))?
                .check()
                .await
                .map_err(|error| classify(&error))
        })
    }
    fn describe(offer: &Self::Offer) -> (String, Option<String>) {
        (offer.version.clone(), offer.body.clone())
    }
    fn download<'a>(&'a self, offer: &'a Self::Offer, progress: Progress<'a>) -> Task<'a, Result<Vec<u8>, Failure>> {
        Box::pin(async move { offer.download(progress, || {}).await.map_err(|error| classify(&error)) })
    }
    fn install(&self, offer: Self::Offer, bytes: Vec<u8>) -> Task<'_, Result<(), Failure>> {
        Box::pin(async move {
            match tauri::async_runtime::spawn_blocking(move || offer.install(bytes)).await {
                Ok(result) => result.map_err(|error| classify(&error)),
                Err(error) => Err(Failure { kind: FailureKind::Other, message: error.to_string() }),
            }
        })
    }
    fn pause_work(&self) -> Task<'_, ()> {
        Box::pin(crate::client::pause_work_for_update())
    }
    fn resume_work(&self) -> Task<'_, ()> {
        Box::pin(crate::client::resume_work_after_failed_update())
    }
    fn relaunch(&self) {
        crate::relaunch_replaced_bundle(&self.0);
    }
    fn window_in_use(&self) -> bool {
        self.0.get_webview_window("main").is_some_and(|window| {
            window.is_visible().unwrap_or(false) && window.is_focused().unwrap_or(false)
        })
    }
    fn maintenance(&self) -> bool {
        crate::maintenance_launch(&self.0)
    }
    fn maintenance_owner_alive(&self) -> bool {
        crate::maintenance_owner_alive(&self.0)
    }
    fn abandon_maintenance(&self) {
        crate::abandon_maintenance(&self.0);
    }
}

pub fn host(app: &AppHandle) -> Arc<TauriHost> {
    Arc::new(TauriHost(app.clone()))
}

/// The user asked for the latest version from a page or the tray. Never refused.
pub fn install_latest(app: &AppHandle) {
    start(&host(app), Want::Install);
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
    start(&host(&app), Want::Check);
    Ok(app.state::<AppUpdate>().state())
}

/// The user asked for the update: check again and install whatever is offered. Never refused.
#[tauri::command]
pub fn app_update_install(window: WebviewWindow, app: AppHandle) -> Result<State, String> {
    caller(&window, &app)?;
    install_latest(&app);
    Ok(app.state::<AppUpdate>().state())
}

#[tauri::command]
pub fn app_update_configure(
    window: WebviewWindow,
    app: AppHandle,
    auto: bool,
) -> Result<State, String> {
    crate::authorized(&window, &app)?;
    let updates = app.state::<AppUpdate>();
    let state = updates.change(|state| state.auto = auto);
    if let Some(path) = &updates.prefs_path {
        write_prefs(path, Prefs { auto })
            .map_err(|error| format!("Unable to save update settings: {error}"))?;
    }
    host(&app).emit(&state);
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
    fn stable_reads_one_second_generation_feed_and_nightly_reads_both() {
        assert_eq!(feeds(Channel::Stable), [STABLE_FEED]);
        assert_eq!(feeds(Channel::Nightly), [STABLE_FEED, NIGHTLY_FEED]);
        assert!(STABLE_FEED.ends_with("/desktop-updates/stable-2.json"));
        assert!(NIGHTLY_FEED.ends_with("/desktop-updates/nightly-2.json"));
        assert!(STABLE_FEED.starts_with("https://"));
    }

    #[test]
    fn the_channel_is_read_from_the_config_command() {
        assert_eq!(parse_channel(r#"{"value":"nightly","source":"strategy.yaml"}"#), Some(Channel::Nightly));
        assert_eq!(parse_channel("{\"value\": \"stable\", \"source\": \"default\"}\n"), Some(Channel::Stable));
        for reply in ["", "nightly", "{}", r#"{"value":"beta"}"#] {
            assert_eq!(parse_channel(reply), None, "{reply}");
        }
    }

    /// The cases of "update_channel reads only a top-level nightly value" in
    /// test/update-check.test.ts.
    #[test]
    fn the_strategy_file_is_read_like_the_cli_reads_it() {
        for (text, nightly) in [
            ("update_channel: nightly", true),
            ("a: 1\nupdate_channel:\t\"nightly\"  # on\r\n", true),
            ("update_channel: 'nightly'", true),
            ("update_channel: stable", false),
            (" update_channel: nightly", false),
            ("update_channel: nightly x", false),
            ("update_channel: \"nightly'", false),
            ("x:\n  update_channel: nightly", false),
        ] {
            assert_eq!(channel_in_text(text).unwrap_or_default() == Channel::Nightly, nightly, "{text:?}");
        }
        assert_eq!(channel_in_text("update_channel: stable # back"), Some(Channel::Stable));
        assert_eq!(channel_in_text("planner: codex\n"), None);
        // A commented-out line says nothing.
        assert_eq!(channel_in_text("# update_channel: nightly\n"), None);
    }

    #[test]
    fn the_active_strategy_is_the_one_read() {
        let home = tempfile::tempdir().unwrap();
        let home = home.path();
        assert_eq!(channel_in_file(home), None, "no strategy");
        std::fs::write(home.join("strategy.yaml"), "update_channel: nightly\n").unwrap();
        assert_eq!(channel_in_file(home), Some(Channel::Nightly));
        std::fs::create_dir(home.join("strategies")).unwrap();
        std::fs::write(home.join("active"), "work\n").unwrap();
        assert_eq!(channel_in_file(home), None, "the named strategy is missing");
        std::fs::write(home.join("strategies/work.yaml"), "update_channel: stable\n").unwrap();
        assert_eq!(channel_in_file(home), Some(Channel::Stable));
        std::fs::write(home.join("active"), "../escape").unwrap();
        assert_eq!(channel_in_file(home), Some(Channel::Nightly), "an unsafe name is ignored");
    }

    #[test]
    fn a_broken_strategy_never_moves_a_nightly_install_to_stable() {
        let home = tempfile::tempdir().unwrap();
        let home = home.path();
        // The command failed and there is no file: keep the last channel, stable at first.
        assert_eq!(effective_channel(None, home, Channel::Nightly), Channel::Nightly);
        assert_eq!(effective_channel(None, home, Channel::default()), Channel::Stable);
        // An invalid strategy still says what it says.
        std::fs::write(home.join("strategy.yaml"), "accounts: [broken\nupdate_channel: nightly\n").unwrap();
        assert_eq!(effective_channel(None, home, Channel::Stable), Channel::Nightly);
        for damaged in ["", "accounts: [broken\n", "update_channel: nigh"] {
            std::fs::write(home.join("strategy.yaml"), damaged).unwrap();
            assert_eq!(effective_channel(None, home, Channel::Nightly), Channel::Nightly, "{damaged:?}");
        }
        // The command's answer wins over the file and the last value.
        std::fs::write(home.join("strategy.yaml"), "update_channel: nightly\n").unwrap();
        assert_eq!(effective_channel(Some(r#"{"value":"stable"}"#), home, Channel::Nightly), Channel::Stable);
    }

    fn picked(current: &str, results: &[Result<Option<&str>, ()>]) -> Result<Option<String>, ()> {
        let down = || Failure { kind: FailureKind::Network, message: "down".into() };
        let results = results.iter().map(|result| result.map_err(|()| down())).collect();
        pick(current, results, |version: &&str| version)
            .map(|offer| offer.map(str::to_owned))
            .map_err(|_| ())
    }

    #[test]
    fn the_highest_newer_version_wins() {
        let nightly = "1.2.0-nightly.202612080000";
        assert_eq!(picked("1.0.0", &[Ok(Some("1.1.0")), Ok(Some(nightly))]), Ok(Some(nightly.into())));
        // A stable X.Y.Z is higher than any X.Y.Z-nightly.N.
        assert_eq!(picked("1.1.0", &[Ok(Some("1.2.0")), Ok(Some(nightly))]), Ok(Some("1.2.0".into())));
        assert_eq!(picked(nightly, &[Ok(Some("1.2.0")), Ok(None)]), Ok(Some("1.2.0".into())));
        assert_eq!(
            picked("1.0.0", &[Ok(Some("1.2.0-nightly.202612090000")), Ok(Some(nightly))]),
            Ok(Some("1.2.0-nightly.202612090000".into()))
        );
    }

    #[test]
    fn nothing_older_or_equal_is_ever_offered() {
        let nightly = "1.2.0-nightly.202612080000";
        assert_eq!(picked(nightly, &[Ok(Some("1.1.9"))]), Ok(None));
        assert_eq!(picked("1.2.0", &[Ok(Some("1.2.0")), Ok(Some(nightly))]), Ok(None));
        assert_eq!(picked("1.0.0", &[Ok(Some("not-a-version"))]), Ok(None));
    }

    #[test]
    fn one_failed_feed_neither_hides_an_update_nor_fails_the_check() {
        assert_eq!(picked("1.0.0", &[Err(()), Ok(Some("1.1.0"))]), Ok(Some("1.1.0".into())));
        assert_eq!(picked("1.0.0", &[Ok(Some("1.1.0")), Err(())]), Ok(Some("1.1.0".into())));
        assert_eq!(picked("1.0.0", &[Ok(None), Err(())]), Ok(None));
        assert_eq!(picked("1.0.0", &[Err(()), Err(())]), Err(()));
        assert_eq!(picked("1.0.0", &[Err(())]), Err(()));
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
    fn preferences_default_to_automatic_and_survive_a_restart() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("nested/updates.json");
        assert_eq!(read_prefs(&path), Prefs::default());
        assert!(Prefs::default().auto);
        write_prefs(&path, Prefs { auto: false }).unwrap();
        assert!(!AppUpdate::new("1.0.0", true, Some(path.clone())).state().auto);
        // A file from a build that kept its own channel still loads.
        std::fs::write(&path, br#"{"channel":"nightly","auto":false}"#).unwrap();
        assert_eq!(read_prefs(&path), Prefs { auto: false });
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

    #[test]
    fn the_updater_requires_the_version_in_the_signed_comment() {
        let config = updater_config("key", false);
        assert_eq!(config["requireSignedVersion"], true);
        assert_eq!(config["pubkey"], "key");
        assert_eq!(config["dangerousInsecureTransportProtocol"], false);
        let parsed: tauri_plugin_updater::Config = serde_json::from_value(config).unwrap();
        assert!(parsed.require_signed_version);
    }

    #[test]
    fn a_read_only_folder_is_a_permission_failure() {
        use tauri_plugin_updater::Error;
        let erofs = Error::Io(std::io::Error::from_raw_os_error(EROFS));
        assert_eq!(classify(&erofs).kind, FailureKind::Permission);
        let read_only = Error::Io(std::io::Error::from(std::io::ErrorKind::ReadOnlyFilesystem));
        assert_eq!(classify(&read_only).kind, FailureKind::Permission);
        assert_eq!(classify(&Error::TempDirNotOnSameMountPoint).kind, FailureKind::Permission);
    }

    #[test]
    fn a_translocated_or_read_only_app_offers_only_the_download() {
        let writable = |_: &Path| Ok(());
        let translocated = Path::new("/private/var/folders/x/T/AppTranslocation/ABCD/d/pacer.app");
        assert_eq!(location_of(translocated, writable), Some(Location::Translocated));
        let mounted = Path::new("/tmp/mounted image/pacer.app");
        assert_eq!(location_of(mounted, |_| Err(std::io::Error::from_raw_os_error(EROFS))), Some(Location::ReadOnly));
        let installed = Path::new("/Applications/pacer.app");
        assert_eq!(location_of(installed, writable), None);
        // A folder this user may not write is reported by the install, not guessed here.
        assert_eq!(location_of(installed, |_| Err(std::io::Error::from_raw_os_error(13))), None);
        let updates = AppUpdate::new("1.0.0", true, None).at(Some(Location::Translocated));
        assert_eq!(updates.state().phase, Phase::Unsupported);
        assert!(!updates.supported(), "no check or install runs");
        let value = serde_json::to_value(updates.state()).unwrap();
        assert_eq!(value["location"], "translocated");
        assert_eq!(serde_json::to_value(AppUpdate::new("1.0.0", true, None).at(None).state()).unwrap()["location"], serde_json::Value::Null);
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Fetch {
        Bytes,
        /// The connection stays open and sends nothing.
        Stall,
        /// A byte every 10 ms, forever.
        Trickle,
        Panic,
    }

    struct Fake {
        updates: AppUpdate,
        offer: Mutex<Option<String>>,
        hold_check: AtomicBool,
        gate: tokio::sync::Semaphore,
        fetch: Mutex<Fetch>,
        finds: std::sync::atomic::AtomicUsize,
        installs: std::sync::atomic::AtomicUsize,
        relaunches: std::sync::atomic::AtomicUsize,
        pauses: std::sync::atomic::AtomicUsize,
        resumes: std::sync::atomic::AtomicUsize,
        window: AtomicBool,
        maintenance: AtomicBool,
        owner_alive: AtomicBool,
        /// Relaunches the exit path would run (`logic::relaunch_on_exit`) even without the
        /// committed-relaunch rule: maintenance itself must have ended.
        honoured: std::sync::atomic::AtomicUsize,
        late_click: AtomicBool,
    }

    fn fake(timing: Timing) -> Arc<Fake> {
        Arc::new(Fake {
            updates: AppUpdate::new("1.0.0", true, None).with_timing(timing),
            offer: Mutex::new(Some("1.1.0".into())),
            hold_check: AtomicBool::new(false),
            gate: tokio::sync::Semaphore::new(0),
            fetch: Mutex::new(Fetch::Bytes),
            finds: Default::default(),
            installs: Default::default(),
            relaunches: Default::default(),
            pauses: Default::default(),
            resumes: Default::default(),
            window: AtomicBool::new(false),
            maintenance: AtomicBool::new(false),
            owner_alive: AtomicBool::new(false),
            honoured: Default::default(),
            late_click: AtomicBool::new(false),
        })
    }

    fn quick() -> Timing {
        Timing {
            first_check: Duration::from_millis(10),
            check_every: Duration::from_secs(3600),
            auto_retry: Duration::from_millis(20),
            stall: Duration::from_secs(5),
            download_cap: Duration::from_secs(10),
            maintenance_poll: Duration::from_millis(5),
            maintenance_limit: Duration::from_secs(5),
            maintenance_hard_limit: Duration::from_secs(10),
            failure_retry: [Duration::from_secs(3600); 2],
        }
    }

    impl Host for Fake {
        type Offer = String;
        fn updates(&self) -> &AppUpdate {
            &self.updates
        }
        fn emit(&self, _: &State) {}
        fn spawn(&self, task: Task<'static, ()>) {
            tokio::spawn(task);
        }
        fn channel_reply(&self) -> Task<'_, Option<String>> {
            Box::pin(async { Some(r#"{"value":"stable"}"#.into()) })
        }
        fn pacer_home(&self) -> PathBuf {
            PathBuf::from("/nonexistent/pacer-home")
        }
        fn find(&self, _: String) -> Task<'_, Result<Option<String>, Failure>> {
            Box::pin(async move {
                self.finds.fetch_add(1, Ordering::SeqCst);
                if self.hold_check.load(Ordering::SeqCst) {
                    self.gate.acquire().await.unwrap().forget();
                }
                Ok(self.offer.lock().unwrap().clone())
            })
        }
        fn describe(offer: &String) -> (String, Option<String>) {
            (offer.clone(), None)
        }
        fn download<'a>(&'a self, _: &'a String, mut progress: Progress<'a>) -> Task<'a, Result<Vec<u8>, Failure>> {
            let fetch = *self.fetch.lock().unwrap();
            Box::pin(async move {
                match fetch {
                    Fetch::Bytes => {
                        progress(4, Some(4));
                        Ok(vec![1, 2, 3, 4])
                    }
                    Fetch::Stall => std::future::pending().await,
                    Fetch::Trickle => loop {
                        progress(1, None);
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    },
                    Fetch::Panic => panic!("download panicked"),
                }
            })
        }
        fn install(&self, _: String, _: Vec<u8>) -> Task<'_, Result<(), Failure>> {
            self.installs.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { Ok(()) })
        }
        fn pause_work(&self) -> Task<'_, ()> {
            self.pauses.fetch_add(1, Ordering::SeqCst);
            Box::pin(async {})
        }
        fn resume_work(&self) -> Task<'_, ()> {
            self.resumes.fetch_add(1, Ordering::SeqCst);
            Box::pin(async {})
        }
        fn relaunch(&self) {
            self.relaunches.fetch_add(1, Ordering::SeqCst);
            if crate::logic::relaunch_on_exit(self.maintenance.load(Ordering::SeqCst), true, false) {
                self.honoured.fetch_add(1, Ordering::SeqCst);
            }
        }
        fn window_in_use(&self) -> bool {
            if self.late_click.swap(false, Ordering::SeqCst) {
                self.updates.install_requested.store(true, Ordering::SeqCst);
            }
            self.window.load(Ordering::SeqCst)
        }
        fn maintenance(&self) -> bool {
            self.maintenance.load(Ordering::SeqCst)
        }
        fn maintenance_owner_alive(&self) -> bool {
            self.owner_alive.load(Ordering::SeqCst)
        }
        fn abandon_maintenance(&self) {
            self.maintenance.store(false, Ordering::SeqCst);
        }
    }

    /// Waits up to five seconds for `done`.
    async fn until(what: &str, done: impl Fn() -> bool) {
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !done() {
            assert!(std::time::Instant::now() < deadline, "timed out waiting for {what}");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    fn idle(host: &Fake) -> bool {
        !host.updates.busy.load(Ordering::SeqCst)
    }

    #[tokio::test]
    async fn a_user_install_during_a_background_check_is_installed() {
        let host = fake(quick());
        host.window.store(true, Ordering::SeqCst);
        host.hold_check.store(true, Ordering::SeqCst);
        start(&host, Want::Automatic);
        until("the check", || host.updates.state().phase == Phase::Checking).await;
        start(&host, Want::Install);
        host.gate.add_permits(1);
        until("the relaunch", || host.relaunches.load(Ordering::SeqCst) == 1).await;
        assert_eq!(host.installs.load(Ordering::SeqCst), 1);
        assert_eq!(host.pauses.load(Ordering::SeqCst), 1);
        until("the run to end", || idle(&host)).await;
        assert!(!host.updates.install_requested.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn a_background_check_does_not_install_under_the_users_hands() {
        let host = fake(quick());
        host.window.store(true, Ordering::SeqCst);
        start(&host, Want::Automatic);
        until("the check", || idle(&host) && host.updates.state().phase == Phase::Available).await;
        assert_eq!(host.installs.load(Ordering::SeqCst), 0);
        // Asking afterwards installs.
        start(&host, Want::Install);
        until("the relaunch", || host.relaunches.load(Ordering::SeqCst) == 1).await;
    }

    #[tokio::test]
    async fn an_install_request_after_the_check_runs_again() {
        let host = fake(quick());
        host.window.store(true, Ordering::SeqCst);
        // The click lands after the check answered, while the run still holds busy: what
        // `start` records when a run is going.
        host.late_click.store(true, Ordering::SeqCst);
        start(&host, Want::Automatic);
        until("the relaunch", || host.relaunches.load(Ordering::SeqCst) == 1).await;
        assert_eq!(host.finds.load(Ordering::SeqCst), 2, "a second run checked again for the request");
    }

    #[tokio::test]
    async fn a_stalled_download_fails_as_a_network_failure_and_frees_the_updater() {
        let host = fake(Timing { stall: Duration::from_millis(50), ..quick() });
        *host.fetch.lock().unwrap() = Fetch::Stall;
        start(&host, Want::Install);
        until("the stall", || idle(&host) && host.updates.state().phase == Phase::Failed).await;
        let state = host.updates.state();
        assert_eq!(state.failure.unwrap().kind, FailureKind::Network);
        assert_eq!(state.version.as_deref(), Some("1.1.0"));
        assert_eq!(host.installs.load(Ordering::SeqCst), 0);
        *host.fetch.lock().unwrap() = Fetch::Bytes;
        start(&host, Want::Install);
        until("the relaunch", || host.relaunches.load(Ordering::SeqCst) == 1).await;
    }

    #[tokio::test]
    async fn a_download_that_never_ends_is_capped() {
        let host = fake(Timing { stall: Duration::from_secs(5), download_cap: Duration::from_millis(150), ..quick() });
        *host.fetch.lock().unwrap() = Fetch::Trickle;
        start(&host, Want::Install);
        until("the cap", || idle(&host) && host.updates.state().phase == Phase::Failed).await;
        assert_eq!(host.updates.state().failure.unwrap().kind, FailureKind::Network);
        assert!(host.updates.state().received > 0);
    }

    #[tokio::test]
    async fn a_panic_during_an_update_frees_the_updater_and_shows_a_failure() {
        let host = fake(quick());
        *host.fetch.lock().unwrap() = Fetch::Panic;
        start(&host, Want::Install);
        until("the panic", || idle(&host)).await;
        let state = host.updates.state();
        assert_eq!(state.phase, Phase::Failed);
        assert_eq!(state.failure.unwrap().kind, FailureKind::Other);
        *host.fetch.lock().unwrap() = Fetch::Bytes;
        start(&host, Want::Install);
        until("the relaunch", || host.relaunches.load(Ordering::SeqCst) == 1).await;
    }

    #[tokio::test]
    async fn a_cancelled_run_frees_the_updater() {
        let host = fake(quick());
        host.updates.busy.store(true, Ordering::SeqCst);
        host.updates.change(|state| state.phase = Phase::Downloading);
        drop(Busy { host: host.clone(), finished: false });
        assert!(idle(&host));
        assert_eq!(host.updates.state().phase, Phase::Failed);
        // A finished run keeps its state.
        host.updates.busy.store(true, Ordering::SeqCst);
        host.updates.change(|state| state.phase = Phase::Installing);
        drop(Busy { host: host.clone(), finished: true });
        assert!(idle(&host));
        assert_eq!(host.updates.state().phase, Phase::Installing);
    }

    #[tokio::test]
    async fn an_install_waits_for_an_old_helpers_launch_to_end() {
        let host = fake(quick());
        host.maintenance.store(true, Ordering::SeqCst);
        start(&host, Want::Install);
        until("the download", || host.updates.state().phase == Phase::Installing).await;
        tokio::time::sleep(Duration::from_millis(60)).await;
        assert_eq!(host.installs.load(Ordering::SeqCst), 0, "the bundle is not swapped under the helper");
        assert_eq!(host.pauses.load(Ordering::SeqCst), 0);
        host.maintenance.store(false, Ordering::SeqCst);
        until("the relaunch", || host.relaunches.load(Ordering::SeqCst) == 1).await;
        assert_eq!(host.installs.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn maintenance_that_never_ends_does_not_hold_the_install() {
        let host = fake(Timing { maintenance_limit: Duration::from_millis(80), ..quick() });
        // Set by the connection (a `maintenance` message) and never followed by `resume`.
        host.maintenance.store(true, Ordering::SeqCst);
        start(&host, Want::Install);
        until("the relaunch", || host.relaunches.load(Ordering::SeqCst) == 1).await;
        assert_eq!(host.installs.load(Ordering::SeqCst), 1);
        assert_eq!(host.pauses.load(Ordering::SeqCst), 1);
        // The exit path really relaunches: the timed-out wait ended maintenance first.
        assert!(!host.maintenance.load(Ordering::SeqCst));
        assert_eq!(host.honoured.load(Ordering::SeqCst), 1, "the relaunch is not dropped at exit");
        assert!(installing_since(&host.updates).is_some(), "the relaunch shares this deadline");
        until("the run to end", || idle(&host)).await;
    }

    #[tokio::test]
    async fn a_live_old_transaction_is_waited_for_up_to_the_hard_limit() {
        let host = fake(Timing {
            maintenance_limit: Duration::from_millis(40),
            maintenance_hard_limit: Duration::from_millis(300),
            ..quick()
        });
        host.maintenance.store(true, Ordering::SeqCst);
        host.owner_alive.store(true, Ordering::SeqCst);
        let started = std::time::Instant::now();
        start(&host, Want::Install);
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert_eq!(host.installs.load(Ordering::SeqCst), 0, "past the limit, but the old transaction is alive");
        until("the relaunch", || host.relaunches.load(Ordering::SeqCst) == 1).await;
        assert!(started.elapsed() >= Duration::from_millis(300));
        assert_eq!(host.honoured.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn the_maintenance_wait_is_bounded() {
        let host = fake(Timing { maintenance_limit: Duration::from_millis(40), ..quick() });
        host.maintenance.store(true, Ordering::SeqCst);
        let started = std::time::Instant::now();
        assert!(!wait_out_maintenance(&*host, started).await);
        assert!(started.elapsed() >= Duration::from_millis(40));
        host.maintenance.store(false, Ordering::SeqCst);
        assert!(wait_out_maintenance(&*host, std::time::Instant::now()).await);
        // The deadline is shared: a wait that starts from an expired install step ends at once.
        host.maintenance.store(true, Ordering::SeqCst);
        let late = std::time::Instant::now();
        assert!(!wait_out_maintenance(&*host, started).await);
        assert!(late.elapsed() < Duration::from_millis(20));
    }

    #[tokio::test]
    async fn the_timer_installs_only_when_the_window_is_not_in_use() {
        let host = fake(quick());
        host.window.store(true, Ordering::SeqCst);
        watch(host.clone());
        until("the first check", || host.updates.state().phase == Phase::Available).await;
        tokio::time::sleep(Duration::from_millis(60)).await;
        assert_eq!(host.installs.load(Ordering::SeqCst), 0);
        host.window.store(false, Ordering::SeqCst);
        until("the relaunch", || host.relaunches.load(Ordering::SeqCst) == 1).await;
    }

    #[tokio::test]
    async fn a_failed_automatic_update_is_tried_again_soon_and_then_left_to_the_regular_check() {
        let host = fake(Timing {
            stall: Duration::from_millis(20),
            failure_retry: [Duration::from_millis(40), Duration::from_millis(80)],
            ..quick()
        });
        *host.fetch.lock().unwrap() = Fetch::Stall;
        watch(host.clone());
        until("the first failure", || idle(&host) && host.updates.state().phase == Phase::Failed).await;
        until("two retries", || host.finds.load(Ordering::SeqCst) == 3 && idle(&host)).await;
        tokio::time::sleep(Duration::from_millis(400)).await;
        assert_eq!(host.finds.load(Ordering::SeqCst), 3, "no third retry before the regular check");
        assert_eq!(host.installs.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn a_retry_after_a_failed_download_installs_once_the_network_is_back() {
        let host = fake(Timing {
            stall: Duration::from_millis(20),
            failure_retry: [Duration::from_millis(40), Duration::from_millis(80)],
            ..quick()
        });
        *host.fetch.lock().unwrap() = Fetch::Stall;
        watch(host.clone());
        until("the first failure", || idle(&host) && host.updates.state().phase == Phase::Failed).await;
        *host.fetch.lock().unwrap() = Fetch::Bytes;
        until("the relaunch", || host.relaunches.load(Ordering::SeqCst) == 1).await;
    }

    #[tokio::test]
    async fn a_failed_service_install_checks_at_once_but_not_on_every_failure() {
        let host = fake(quick());
        host.window.store(true, Ordering::SeqCst);
        check_after_service_failure(&host);
        until("the check", || idle(&host) && host.updates.state().phase == Phase::Available).await;
        check_after_service_failure(&host);
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert_eq!(host.finds.load(Ordering::SeqCst), 1);
        assert_eq!(host.installs.load(Ordering::SeqCst), 0, "the user is looking at the page");
    }

    #[tokio::test]
    async fn an_unsupported_build_never_checks() {
        let host = Arc::new(Fake { updates: AppUpdate::new("1.0.0", true, None).at(Some(Location::ReadOnly)), ..Arc::into_inner(fake(quick())).unwrap() });
        start(&host, Want::Install);
        watch(host.clone());
        tokio::time::sleep(Duration::from_millis(40)).await;
        assert_eq!(host.finds.load(Ordering::SeqCst), 0);
    }
}
