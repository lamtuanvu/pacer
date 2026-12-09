use reqwest::Url;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct TakeoverDismissal {
    schema: u32,
    sha256: String,
    cdhash: String,
}

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct TakeoverAcknowledgement {
    schema: u32,
    transaction_id: String,
}

/// Reads a small private record without following a symlink at its name.
fn read_private_record(config: &Path, name: &str) -> Option<Vec<u8>> {
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt;
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(config.join(name))
        .ok()?;
    let metadata = file.metadata().ok()?;
    if !metadata.is_file() || metadata.len() > 1024 {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(1025).read_to_end(&mut bytes).ok()?;
    (bytes.len() <= 1024).then_some(bytes)
}

fn write_private_record(config: &Path, name: &str, bytes: &[u8]) -> Result<(), String> {
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
    use std::io::Write;
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(config).map_err(|e| e.to_string())?;
    let temp = config.join(format!(".{name}-{}-{}.tmp", std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_err(|e| e.to_string())?.as_nanos()));
    let mut file = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&temp).map_err(|e| e.to_string())?;
    let result = (|| -> std::io::Result<()> {
        file.write_all(bytes)?;
        file.sync_all()?;
        std::fs::rename(&temp, config.join(name))?;
        std::fs::File::open(config)?.sync_all()
    })();
    if result.is_err() { let _ = std::fs::remove_file(temp); }
    result.map_err(|e| e.to_string())
}

pub fn takeover_dismissed(config: &Path, identity: &pacer_desktop::ota::bootstrap_identity::LegacyExecutable) -> bool {
    let Some(bytes) = read_private_record(config, "takeover-dismissed.json") else { return false };
    let Ok(record) = serde_json::from_slice::<TakeoverDismissal>(&bytes) else { return false };
    record.schema == 1 && record.sha256 == identity.sha256 && record.cdhash == identity.cdhash
}

pub fn dismiss_takeover(config: &Path, identity: &pacer_desktop::ota::bootstrap_identity::LegacyExecutable) -> Result<(), String> {
    let bytes = serde_json::to_vec(&TakeoverDismissal { schema: 1, sha256: identity.sha256.clone(), cdhash: identity.cdhash.clone() }).map_err(|e| e.to_string())?;
    write_private_record(config, "takeover-dismissed.json", &bytes)
}

/// Whether the user already saw the restored outcome of this transaction.
pub fn takeover_acknowledged(config: &Path, transaction_id: &str) -> bool {
    read_private_record(config, "takeover-acknowledged.json")
        .and_then(|bytes| serde_json::from_slice::<TakeoverAcknowledgement>(&bytes).ok())
        .is_some_and(|record| record.schema == 1 && record.transaction_id == transaction_id)
}

pub fn acknowledge_takeover(config: &Path, transaction_id: &str) -> Result<(), String> {
    let bytes = serde_json::to_vec(&TakeoverAcknowledgement { schema: 1, transaction_id: transaction_id.into() }).map_err(|e| e.to_string())?;
    write_private_record(config, "takeover-acknowledged.json", &bytes)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LaunchGate { Takeover, Version }
/// Detection runs before the version gate, because a takeover build commonly
/// reports another version; only a dismissal lets the version gate decide.
pub fn launch_gate(candidate: bool, dismissed: bool) -> LaunchGate {
    if candidate && !dismissed { LaunchGate::Takeover } else { LaunchGate::Version }
}

/// Whether the launch-time takeover page may be shown for a detected candidate.
/// `keep: true` is the user's own choice at Welcome, so its candidate is never
/// offered at launch: Settings → Updates is its only way in, on explicit action.
pub fn launch_offer(keep: bool, dismissed: bool) -> bool {
    !keep && launch_gate(true, dismissed) == LaunchGate::Takeover
}

/// A plain kebab-case word is the only thing a reason code may name; a path,
/// a label or a PID reads as `None`.
fn safe_reason_word(value: &str) -> Option<&str> {
    (!value.is_empty()
        && value.len() <= 64
        && value
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'))
    .then_some(value)
}

/// Splits a public takeover reason code (`<step>:<error>` or
/// `<step>:<error>:<predicate>`) into the step that failed and the check inside
/// it. Only these short public names are ever logged: anything that is not a
/// plain kebab-case word reads as `unknown`.
pub fn takeover_failure_step(reason: &str) -> (&str, &str) {
    let mut parts = reason.split(':');
    let step = parts.next().unwrap_or("");
    let error = parts.next().unwrap_or("");
    let predicate = parts.next().unwrap_or("");
    let step = safe_reason_word(step).unwrap_or("unknown");
    let predicate = safe_reason_word(predicate)
        .or_else(|| safe_reason_word(error))
        .unwrap_or("unknown");
    (step, predicate)
}

/// What the desktop does about unfinished takeover transactions.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UnfinishedTakeoverNext {
    /// A recovery job or a running helper owns the transaction.
    Wait,
    /// No recovery job is loaded for this transaction, for example because
    /// the helper was killed before it armed one: run recovery once.
    Recover(String),
    /// Recovery cannot finish on its own.
    Failed(StuckTakeover),
}

/// Why an unfinished transaction needs attention.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StuckTakeover {
    /// This desktop's recovery run left it unfinished.
    Unrecovered,
    /// Its manifest or journal cannot be read or validated.
    Unreadable,
    /// Another app copy or an earlier boot started it, so this desktop does not
    /// run its recovery.
    NotThisApp,
}

/// `started_here` says whether a transaction's recorded origin is this
/// running app in this boot (see [`started_by_this_app`]).
pub fn unfinished_takeover_next(
    unfinished: &[pacer_desktop::ota::takeover::journal::UnfinishedTakeover],
    recovery_loaded: impl Fn(&str) -> bool,
    attempted: &std::collections::HashSet<String>,
    started_here: impl Fn(&pacer_desktop::ota::takeover::journal::TakeoverOrigin) -> bool,
) -> Option<UnfinishedTakeoverNext> {
    if unfinished.is_empty() {
        return None;
    }
    if unfinished.iter().any(|tx| !tx.readable) {
        return Some(UnfinishedTakeoverNext::Failed(StuckTakeover::Unreadable));
    }
    if let Some(tx) = unfinished.iter().find(|tx| !recovery_loaded(&tx.transaction_id)) {
        if !tx.origin.as_ref().is_some_and(&started_here) {
            return Some(UnfinishedTakeoverNext::Failed(StuckTakeover::NotThisApp));
        }
        if attempted.contains(&tx.transaction_id) {
            return Some(UnfinishedTakeoverNext::Failed(StuckTakeover::Unrecovered));
        }
        return Some(UnfinishedTakeoverNext::Recover(tx.transaction_id.clone()));
    }
    Some(UnfinishedTakeoverNext::Wait)
}

/// Whether a transaction was authorized from this running app bundle (its
/// bundled CLI, compared after resolving both paths) during the current boot.
/// Anything unknown is not this app.
pub fn started_by_this_app(
    recorded: &pacer_desktop::ota::takeover::journal::TakeoverOrigin,
    app_cli: Option<&Path>,
    boot_id: Option<&str>,
) -> bool {
    let (Some(app_cli), Some(boot_id)) = (app_cli, boot_id) else {
        return false;
    };
    match (recorded.bundled_cli.canonicalize(), app_cli.canonicalize()) {
        (Ok(recorded_cli), Ok(app_cli)) => recorded_cli == app_cli && recorded.boot_id == boot_id,
        _ => false,
    }
}

/// An unanswerable recovery-job query (`None`: no release trust; `Err`:
/// launchd failed) counts as not loaded for recovery: a job that is in fact
/// running holds the transaction lock, so recovery waits for it.
pub fn recovery_job_loaded_for_recovery<E>(query: Option<Result<bool, E>>) -> bool {
    matches!(query, Some(Ok(true)))
}

/// For pruning the same query counts as loaded, so a job's program (the
/// transaction's helper copy) is never deleted while the job may exist.
pub fn recovery_job_loaded_for_pruning<E>(query: Option<Result<bool, E>>) -> bool {
    !matches!(query, Some(Ok(false)))
}

/// The public reason shown with a stuck transaction's recovery-failed page.
pub fn takeover_failure_reason(next: &UnfinishedTakeoverNext) -> Option<&'static str> {
    match next {
        UnfinishedTakeoverNext::Failed(StuckTakeover::Unreadable) => Some("journal:unreadable"),
        UnfinishedTakeoverNext::Failed(StuckTakeover::NotThisApp) => Some("journal:foreign"),
        _ => None,
    }
}

/// The bundled page takeover transactions hold before the desktop may install,
/// start, sign in to or otherwise act on the service. `latest` is the newest
/// finished transaction and whether its restored outcome was already shown.
pub fn takeover_gate(
    unfinished: Option<UnfinishedTakeoverNext>,
    latest: Option<(pacer_desktop::ota::takeover::journal::TakeoverState, bool)>,
) -> Option<&'static str> {
    use pacer_desktop::ota::takeover::journal::TakeoverState;
    match unfinished {
        Some(UnfinishedTakeoverNext::Failed { .. }) => return Some("takeoverFailed"),
        Some(_) => return Some("takeoverProgress"),
        None => {}
    }
    match latest {
        Some((TakeoverState::RecoveryFailed, _)) => Some("takeoverFailed"),
        Some((TakeoverState::Restored, false)) => Some("takeoverRestored"),
        _ => None,
    }
}

/// The offer's best-effort facts are read again on every pass, also while the
/// cached inspection is reused; a read that fails shows as unknown.
pub fn refresh_takeover_work(inspection: &mut Value, version: Option<&str>, tasks: Option<usize>, terminals: Option<usize>) {
    inspection["currentVersion"] = serde_json::json!(version);
    inspection["work"] = serde_json::json!({"tasks":tasks,"terminals":terminals});
}

/// Shown when the service was replaced but the terminal command was not
/// switched. The error itself goes only to the log.
pub const TAKEOVER_RELINK_FAILED: (&str, &str) = (
    "Terminal command not changed",
    "The app's service is running, but the terminal command still runs another build. To switch it, move ~/.local/bin/pacer aside and reopen pacer, which offers to recreate the command.",
);

/// What follows a takeover the helper did not commit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TakeoverFailureNext {
    /// A transaction started: show its journal's page now.
    Show(&'static str),
    /// Nothing changed: offer the choice again with an error.
    Reoffer,
}

pub fn takeover_failure_next(gate: Option<&'static str>) -> TakeoverFailureNext {
    gate.map_or(TakeoverFailureNext::Reoffer, TakeoverFailureNext::Show)
}

/// Pages that wait for the user's choice; the lifecycle reconnects slowly there.
pub fn waiting_for_choice(page: Option<&str>) -> bool {
    matches!(page, Some("outdatedService" | "unverifiedService" | "takeover" | "takeoverRestored" | "takeoverFailed"))
}

pub fn recovery_for(bundle_app: bool, bundled_cli: bool, external_cli: bool) -> Option<&'static str> {
    if bundled_cli || external_cli {
        None
    } else if bundle_app {
        Some("incomplete")
    } else {
        Some("install")
    }
}

pub fn relink_needed(consented: bool, keep: bool, bundled: bool, missing: bool) -> bool {
    consented && !keep && bundled && missing
}

/// How Consent / UseApp should move an existing service in a release-trust build.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConsentServicePlan {
    /// Create/replace the terminal link and let managed install own the service.
    Managed { replace_link: bool, reinstall: bool },
    /// Record consent only; ADR 0011 takeover moves the service and relinks after commit.
    Takeover,
}

/// OTA-trusted UseApp over a registration detect_takeover would offer must not
/// relink first (that hides the candidate). Plain Consent (replace=false) keeps
/// today's Existing page / Keep mine path. Fresh installs and non-OTA builds keep
/// the managed path.
pub fn consent_service_plan(
    ota_trusted: bool,
    takeover_offerable: bool,
    replace: bool,
) -> ConsentServicePlan {
    if ota_trusted && takeover_offerable && replace {
        ConsentServicePlan::Takeover
    } else {
        ConsentServicePlan::Managed {
            replace_link: replace,
            reinstall: replace,
        }
    }
}

/// An Identity refusal on managed install is not transient: stop masking a Running
/// job as NotLoaded so Connect / takeover detection can run.
pub fn reinstall_after_install_error(reinstall: bool, action: &str, identity: bool) -> bool {
    if reinstall && identity && action == "install" {
        false
    } else {
        reinstall
    }
}

/// Consent-authorized takeover commits once active work counts are known and idle.
/// Unknown counts (`None`) are never idle; for a pending UseApp takeover they open
/// the review offer on the first evaluation (see [`service_move_decision`]).
pub fn consent_takeover_idle(tasks: Option<usize>, terminals: Option<usize>) -> bool {
    matches!((tasks, terminals), (Some(0), Some(0)))
}

/// True when either work-count probe failed or timed out.
pub fn consent_takeover_counts_unknown(tasks: Option<usize>, terminals: Option<usize>) -> bool {
    tasks.is_none() || terminals.is_none()
}

/// Busy deferrals allowed per launch. Each watcher recheck (about every 20 s) and each
/// lifecycle retry counts as one, so the cap can be reached well before ten minutes when
/// no service is loaded.
pub const OWN_LINK_BUSY_DEFER_CAP: u32 = 30;

/// True when Busy deferrals for this launch have hit the cap.
pub fn own_link_busy_deferrals_exhausted(deferrals: u32) -> bool {
    deferrals >= OWN_LINK_BUSY_DEFER_CAP
}

/// Busy refusals do not consume the once-per-launch attempt; every other outcome does.
pub fn own_link_repair_claims_launch_attempt(busy_refusal: bool) -> bool {
    !busy_refusal
}

/// First automatic service-move attempt for this app launch.
/// Own-link: claim on any outcome except a transient Busy (Busy may retry while
/// connected, up to [`OWN_LINK_BUSY_DEFER_CAP`]). Consent takeover: claim when the
/// helper path is entered; reset only for failures before the helper was spawned.
pub fn claim_once_per_launch(attempted: &AtomicBool) -> bool {
    !attempted.swap(true, Ordering::SeqCst)
}

/// User-facing managed-service failure stays generic; the log must keep the cause.
pub fn managed_service_failure_log(action: &str, error: &str) -> String {
    format!("pacer lifecycle: managed service {action} refused: {error}")
}

/// Session / watcher decision for deferred automatic service moves.
/// Mutating work must run in `run()` after the session ends — never inside
/// `connected()` or a `select!` arm raced with listen/heartbeat/health.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ServiceMoveDecision {
    /// Nothing pending.
    None,
    /// Stay connected; re-check later (work busy or counts unknown).
    Defer,
    /// End the session so the lifecycle can repair outside any select!.
    ReadyOwnLinkRepair,
    /// End the session so the lifecycle can take over outside any select!.
    ReadyConsentTakeover,
    /// Cancel automatic moves and show the ADR 0011 review offer.
    OfferReview,
}

/// Inputs for [`service_move_decision`]. Flags for repair and UseApp takeover are separate.
/// `consent_authorized` is true only after Use the app's service in this launch
/// (`first_run.consent_takeover` / pending flag) — never inferred from disk alone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ServiceMoveInput {
    pub pending_own_link_repair: bool,
    pub pending_consent_takeover: bool,
    pub repair_attempted: bool,
    pub consent_attempted: bool,
    pub dismissed: bool,
    pub reviewing: bool,
    pub idle: bool,
    /// Work-count probes failed or timed out (`None`).
    pub counts_unknown: bool,
    pub repair_eligible: bool,
    pub consent_authorized: bool,
    pub candidate_present: bool,
}

/// Pure lifecycle decision: when to schedule a move, defer, or honour dismissal.
pub fn service_move_decision(input: ServiceMoveInput) -> ServiceMoveDecision {
    // User decisions win: Keep mine / Not now / Review cancel the automatic path.
    if input.dismissed {
        return ServiceMoveDecision::None;
    }
    if input.reviewing && input.candidate_present {
        return ServiceMoveDecision::OfferReview;
    }
    if input.repair_eligible && !input.repair_attempted {
        return if input.idle {
            ServiceMoveDecision::ReadyOwnLinkRepair
        } else {
            ServiceMoveDecision::Defer
        };
    }
    if input.consent_authorized && input.candidate_present && !input.consent_attempted {
        // Unknown counts on the first evaluation: stop waiting and let the user
        // decide on the existing takeover offer (do not wait forever silently).
        if input.counts_unknown {
            return ServiceMoveDecision::OfferReview;
        }
        return if input.idle {
            ServiceMoveDecision::ReadyConsentTakeover
        } else {
            ServiceMoveDecision::Defer
        };
    }
    ServiceMoveDecision::None
}

/// Session end codes that schedule a mutating move in `run()` (outside select!).
pub fn service_move_ready_code(decision: ServiceMoveDecision) -> Option<&'static str> {
    match decision {
        ServiceMoveDecision::ReadyOwnLinkRepair => Some("own-link-repair-ready"),
        ServiceMoveDecision::ReadyConsentTakeover => Some("consent-takeover-ready"),
        ServiceMoveDecision::OfferReview => Some("takeover"),
        ServiceMoveDecision::None | ServiceMoveDecision::Defer => None,
    }
}

/// Whether a lifecycle connection error means a deferred service move should run next.
pub fn is_service_move_ready(error: &str) -> bool {
    matches!(error, "own-link-repair-ready" | "consent-takeover-ready" | "owned-service-restart-ready")
}

/// How `run()`'s Connect arm should handle a connection / resume error.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConnectErrorKind {
    /// Run `perform_*` outside select! (own-link repair, owned restart, consent takeover).
    ServiceMove,
    /// Keep waiting on the shell version / takeover page for an explicit user choice.
    WaitForUserChoice,
    /// Keep cookies and try `resume_signed_in_session` when a Session is still held.
    TrySessionReuse,
    /// Clear / diagnose and fall through to the generic recovery page.
    Recover,
}

/// Classify a Connect-arm error the same way for `connected()` and for `resume_signed_in_session()`.
pub fn classify_connect_error(error: &str, session_present: bool) -> ConnectErrorKind {
    if is_service_move_ready(error) {
        ConnectErrorKind::ServiceMove
    } else if matches!(error, "outdatedService" | "unverifiedService" | "takeover") {
        ConnectErrorKind::WaitForUserChoice
    } else if session_present && session_reuse_eligible(error) {
        ConnectErrorKind::TrySessionReuse
    } else {
        ConnectErrorKind::Recover
    }
}

pub fn dismiss_relink(url: &Url, current: Option<&Url>) -> bool {
    url.as_str() == "tauri://localhost/index.html?state=starting" && bundled_shell(current)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ServiceRelease {
    Matched,
    Older,
    Newer,
    Unknown,
}

pub fn service_release(app: &str, live_service: Option<&str>) -> ServiceRelease {
    let parse = |value: &str| {
        semver::Version::parse(value)
            .ok()
            .filter(|version| version.pre.is_empty() && version.build.is_empty())
    };
    match (parse(app), live_service.and_then(parse)) {
        (Some(app), Some(service)) if app == service => ServiceRelease::Matched,
        (Some(app), Some(service)) if service < app => ServiceRelease::Older,
        (Some(_), Some(_)) => ServiceRelease::Newer,
        _ => ServiceRelease::Unknown,
    }
}

pub fn display_service_release(live_service: Option<&str>) -> String {
    live_service
        .filter(|value| value.len() <= 32)
        .and_then(|value| semver::Version::parse(value).ok())
        .filter(|version| version.pre.is_empty() && version.build.is_empty())
        .map(|version| version.to_string())
        .unwrap_or_else(|| "Unknown".into())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ServiceGate {
    Open,
    ExplainOlder,
    ExplainUnknown,
}

pub fn service_gate(app: &str, live_service: Option<&str>, accepted: Option<&str>) -> ServiceGate {
    match service_release(app, live_service) {
        ServiceRelease::Older if accepted != Some(live_service.unwrap_or("")) => {
            ServiceGate::ExplainOlder
        }
        ServiceRelease::Unknown if accepted != Some(live_service.unwrap_or("")) => {
            ServiceGate::ExplainUnknown
        }
        _ => ServiceGate::Open,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HandoverDecision {
    /// Call `service.handover` for the newer connected service.
    Call,
    /// No call; persist the connected service version (first run or downgrade).
    StoreOnly,
    /// Do nothing.
    None,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ServiceRestartDecision {
    Restart,
    NoRestart,
}

/// Inputs for [`service_restart_decision`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ServiceRestartInput<'a> {
    pub app: &'a str,
    pub live_service: Option<&'a str>,
    pub job_state: JobState,
    /// The installation record names this app's bundled CLI (ADR 0021).
    pub owner: bool,
    /// The loaded job runs the bundled CLI and no old update journal holds it.
    /// Consulted only when the app is not the recorded owner.
    pub owned: bool,
    pub attached: bool,
    pub maintenance: bool,
    pub update_transaction: bool,
    pub adoption: bool,
    pub already_attempted: bool,
}

/// Whether to put the answering service onto the bundled binary.
///
/// The recorded owner restarts any version difference, and an unloaded job; no update
/// state gates it (ADR 0034). `maintenance` is an old version's helper still working.
/// Without an owner record only an older, running job of this bundle is restarted.
pub fn service_restart_decision(input: ServiceRestartInput<'_>) -> ServiceRestartDecision {
    let blocked = input.already_attempted
        || input.attached
        || input.maintenance
        || input.adoption
        || input.job_state == JobState::Foreign;
    let wanted = if input.owner {
        input.live_service != Some(input.app) || input.job_state == JobState::NotLoaded
    } else {
        !input.update_transaction
            && input.owned
            && input.job_state == JobState::Running
            && service_release(input.app, input.live_service) == ServiceRelease::Older
    };
    if !blocked && wanted {
        ServiceRestartDecision::Restart
    } else {
        ServiceRestartDecision::NoRestart
    }
}

pub fn handover_decision(
    remembered: Option<&str>,
    connected: &str,
    attached: bool,
    update_transaction: bool,
) -> HandoverDecision {
    if attached || update_transaction {
        return HandoverDecision::None;
    }
    let remembered = match remembered {
        Some(value) => value,
        None => return HandoverDecision::StoreOnly,
    };
    let parse = |value: &str| semver::Version::parse(value).ok().filter(|v| v.pre.is_empty() && v.build.is_empty());
    match (parse(connected), parse(remembered)) {
        (Some(connected), Some(remembered)) if connected > remembered => HandoverDecision::Call,
        // Downgrade (or older installed app): store the connected version so the
        // next upgrade compares against it.
        (Some(connected), Some(remembered)) if connected < remembered => HandoverDecision::StoreOnly,
        _ => HandoverDecision::None,
    }
}

/// `service.handover` settled the upgrade unless it answered `deferred: true`.
pub fn handover_reply_settled(reply: &serde_json::Value) -> bool {
    reply.get("deferred") != Some(&serde_json::Value::Bool(true))
}

#[cfg(test)]
mod handover_tests {
    use super::*;

    #[test]
    fn deferred_handover_reply_is_not_settled() {
        assert!(handover_reply_settled(&serde_json::json!({"summary": "ok"})));
        assert!(handover_reply_settled(&serde_json::json!({"deferred": false})));
        assert!(!handover_reply_settled(&serde_json::json!({"deferred": true})));
    }
    #[test]
    fn handover_calls_when_service_is_newer() {
        assert_eq!(
            handover_decision(Some("0.1.0"), "0.2.0", false, false),
            HandoverDecision::Call
        );
    }

    #[test]
    fn handover_does_not_call_when_same() {
        assert_eq!(
            handover_decision(Some("0.1.0"), "0.1.0", false, false),
            HandoverDecision::None
        );
    }

    #[test]
    fn handover_does_not_call_when_older() {
        // Downgrade: store the connected (older) version instead of calling.
        assert_eq!(
            handover_decision(Some("0.2.0"), "0.1.0", false, false),
            HandoverDecision::StoreOnly
        );
    }

    #[test]
    fn handover_does_not_call_when_attached() {
        assert_eq!(
            handover_decision(Some("0.1.0"), "0.2.0", true, false),
            HandoverDecision::None
        );
    }

    #[test]
    fn handover_does_not_call_during_update_transaction() {
        assert_eq!(
            handover_decision(Some("0.1.0"), "0.2.0", false, true),
            HandoverDecision::None
        );
    }

    #[test]
    fn handover_first_run_stores_only() {
        assert_eq!(
            handover_decision(None, "0.2.0", false, false),
            HandoverDecision::StoreOnly
        );
    }

    #[test]
    fn handover_first_run_none_remembered() {
        assert_eq!(
            handover_decision(None, "1.0.0", false, false),
            HandoverDecision::StoreOnly
        );
    }

    #[test]
    fn handover_no_call_unparsable_or_prerelease() {
        // Unparsable connected version.
        assert_eq!(
            handover_decision(Some("0.1.0"), "not-a-version", false, false),
            HandoverDecision::None
        );
        // Prerelease connected version.
        assert_eq!(
            handover_decision(Some("0.1.0"), "0.2.0-rc.1", false, false),
            HandoverDecision::None
        );
        // Prerelease remembered version.
        assert_eq!(
            handover_decision(Some("0.2.0-rc.1"), "0.3.0", false, false),
            HandoverDecision::None
        );
    }

    #[test]
    fn handover_no_call_update_transaction_in_progress() {
        assert_eq!(
            handover_decision(Some("0.1.0"), "0.2.0", false, true),
            HandoverDecision::None
        );
    }

    #[test]
    fn handover_downgrade_stores_connected() {
        assert_eq!(
            handover_decision(Some("1.2.0"), "1.1.0", false, false),
            HandoverDecision::StoreOnly
        );
    }
}

#[cfg(test)]
mod service_restart_tests {
    use super::*;

    #[test]
    fn owned_older_restarts() {
        assert_eq!(
            service_restart_decision(ServiceRestartInput { app: "0.18.5", live_service: Some("0.18.4"), job_state: JobState::Running, owner: false, owned: true, attached: false, maintenance: false, update_transaction: false, adoption: false, already_attempted: false }),
            ServiceRestartDecision::Restart
        );
    }

    #[test]
    fn foreign_does_not_restart() {
        assert_eq!(
            service_restart_decision(ServiceRestartInput { app: "0.18.5", live_service: Some("0.18.4"), job_state: JobState::Running, owner: false, owned: false, attached: false, maintenance: false, update_transaction: false, adoption: false, already_attempted: false }),
            ServiceRestartDecision::NoRestart
        );
    }

    #[test]
    fn attached_does_not_restart() {
        assert_eq!(
            service_restart_decision(ServiceRestartInput { app: "0.18.5", live_service: Some("0.18.4"), job_state: JobState::Running, owner: false, owned: true, attached: true, maintenance: false, update_transaction: false, adoption: false, already_attempted: false }),
            ServiceRestartDecision::NoRestart
        );
    }

    #[test]
    fn in_flight_does_not_restart() {
        assert_eq!(
            service_restart_decision(ServiceRestartInput { app: "0.18.5", live_service: Some("0.18.4"), job_state: JobState::Running, owner: false, owned: true, attached: false, maintenance: true, update_transaction: false, adoption: false, already_attempted: false }),
            ServiceRestartDecision::NoRestart
        );
        assert_eq!(
            service_restart_decision(ServiceRestartInput { app: "0.18.5", live_service: Some("0.18.4"), job_state: JobState::Running, owner: false, owned: true, attached: false, maintenance: false, update_transaction: true, adoption: false, already_attempted: false }),
            ServiceRestartDecision::NoRestart
        );
        assert_eq!(
            service_restart_decision(ServiceRestartInput { app: "0.18.5", live_service: Some("0.18.4"), job_state: JobState::Running, owner: false, owned: true, attached: false, maintenance: false, update_transaction: false, adoption: true, already_attempted: false }),
            ServiceRestartDecision::NoRestart
        );
    }

    #[test]
    fn already_attempted_does_not_restart() {
        assert_eq!(
            service_restart_decision(ServiceRestartInput { app: "0.18.5", live_service: Some("0.18.4"), job_state: JobState::Running, owner: false, owned: true, attached: false, maintenance: false, update_transaction: false, adoption: false, already_attempted: true }),
            ServiceRestartDecision::NoRestart
        );
    }

    #[test]
    fn same_or_newer_does_not_restart() {
        assert_eq!(
            service_restart_decision(ServiceRestartInput { app: "0.18.5", live_service: Some("0.18.5"), job_state: JobState::Running, owner: false, owned: true, attached: false, maintenance: false, update_transaction: false, adoption: false, already_attempted: false }),
            ServiceRestartDecision::NoRestart
        );
        assert_eq!(
            service_restart_decision(ServiceRestartInput { app: "0.18.5", live_service: Some("0.18.6"), job_state: JobState::Running, owner: false, owned: true, attached: false, maintenance: false, update_transaction: false, adoption: false, already_attempted: false }),
            ServiceRestartDecision::NoRestart
        );
    }

    #[test]
    fn stopped_does_not_restart() {
        assert_eq!(
            service_restart_decision(ServiceRestartInput { app: "0.18.5", live_service: Some("0.18.4"), job_state: JobState::Stopped, owner: false, owned: true, attached: false, maintenance: false, update_transaction: false, adoption: false, already_attempted: false }),
            ServiceRestartDecision::NoRestart
        );
    }

    fn owner(live_service: Option<&str>, job_state: JobState) -> ServiceRestartInput<'_> {
        ServiceRestartInput {
            app: "0.18.5",
            live_service,
            job_state,
            owner: true,
            owned: false,
            attached: false,
            maintenance: false,
            update_transaction: false,
            adoption: false,
            already_attempted: false,
        }
    }

    #[test]
    fn the_owner_converges_every_version_difference() {
        use JobState::{Running, Stopped, Unknown};
        use ServiceRestartDecision::{NoRestart, Restart};
        for job in [Running, Stopped, Unknown] {
            for live in [Some("0.18.4"), Some("0.18.6"), Some("0.18.5-nightly.1"), None] {
                assert_eq!(service_restart_decision(owner(live, job)), Restart, "{live:?} {job:?}");
            }
            assert_eq!(service_restart_decision(owner(Some("0.18.5"), job)), NoRestart, "{job:?}");
        }
        // An unloaded job is registered again even when the answering version matches.
        assert_eq!(service_restart_decision(owner(Some("0.18.5"), JobState::NotLoaded)), Restart);
        // A job serving another pacer folder is never touched.
        assert_eq!(service_restart_decision(owner(Some("0.18.4"), JobState::Foreign)), NoRestart);
    }

    #[test]
    fn only_work_in_flight_defers_the_owner() {
        use ServiceRestartDecision::{NoRestart, Restart};
        let older = owner(Some("0.18.4"), JobState::Running);
        // A transaction an old service still reports is leftover state.
        assert_eq!(
            service_restart_decision(ServiceRestartInput { update_transaction: true, ..older }),
            Restart
        );
        for deferred in [
            ServiceRestartInput { maintenance: true, ..older },
            ServiceRestartInput { adoption: true, ..older },
            ServiceRestartInput { attached: true, ..older },
            ServiceRestartInput { already_attempted: true, ..older },
        ] {
            assert_eq!(service_restart_decision(deferred), NoRestart, "{deferred:?}");
        }
    }

    #[test]
    fn the_owner_installs_a_service_that_is_not_answering() {
        use HealthProbe::{NoAnswer, Refused, Unreachable};
        use JobState::{NotLoaded, Running, Stopped, Unknown};
        // Nothing listens and the job is not running: at once.
        for (job, action) in [
            (NotLoaded, RecoveryAction::Install),
            (Stopped, RecoveryAction::Start),
            (Unknown, RecoveryAction::Start),
        ] {
            let mut lifecycle = Lifecycle { owner: true, ..Lifecycle::default() };
            assert_eq!(lifecycle.step(0, Refused, job, false), action, "{job:?}");
            assert_eq!(service_steps(action, true), ["install"], "{job:?}");
        }
        // Otherwise after 30 seconds of silence.
        for (health, job) in [
            (Refused, Running),
            (NoAnswer, Running),
            (Unreachable, Running),
            (NoAnswer, NotLoaded),
            (NoAnswer, Stopped),
            (NoAnswer, Unknown),
            (Unreachable, NotLoaded),
            (Unreachable, Stopped),
            (Unreachable, Unknown),
        ] {
            let mut lifecycle = Lifecycle { owner: true, ..Lifecycle::default() };
            for now in [0, 15, 29] {
                assert_eq!(lifecycle.step(now, health, job, false), RecoveryAction::Wait, "{health:?} {job:?}");
            }
            assert_eq!(lifecycle.step(30, health, job, false), RecoveryAction::Restart, "{health:?} {job:?}");
        }
        for health in [Refused, NoAnswer, Unreachable] {
            let mut lifecycle = Lifecycle { owner: true, ..Lifecycle::default() };
            for now in [0, 30, 60, 90] {
                assert!(
                    matches!(
                        lifecycle.step(now, health, JobState::Foreign, false),
                        RecoveryAction::Foreign | RecoveryAction::Wait
                    ),
                    "{health:?}"
                );
            }
        }
    }

    #[test]
    fn the_owner_retries_every_20_seconds_then_every_5_minutes() {
        use HealthProbe::Refused;
        let mut lifecycle = Lifecycle { owner: true, ..Lifecycle::default() };
        // Each attempt takes 5 s on this fake clock and fails.
        let mut now = 0;
        for wait in [20, 20, 300, 300] {
            assert_eq!(lifecycle.step(now, Refused, JobState::NotLoaded, false), RecoveryAction::Install, "at {now}");
            now += 5;
            lifecycle.failed(now);
            assert!(lifecycle.failing());
            assert_eq!(lifecycle.step(now + wait - 1, Refused, JobState::NotLoaded, false), RecoveryAction::Wait, "before {wait}");
            now += wait;
        }
        // The user's retry is immediate, and starts the count again.
        assert_eq!(lifecycle.step(now, Refused, JobState::NotLoaded, false), RecoveryAction::Install);
        lifecycle.failed(now);
        lifecycle.retry();
        assert!(!lifecycle.failing());
        assert_eq!(lifecycle.step(now + 1, Refused, JobState::NotLoaded, false), RecoveryAction::Install);
        // A healthy service ends the backoff.
        for _ in 0..3 {
            lifecycle.failed(now);
        }
        assert_eq!(lifecycle.step(now + 2, HealthProbe::Ready, JobState::Running, false), RecoveryAction::Connect);
        assert!(!lifecycle.failing());
    }

    #[test]
    fn the_backoff_also_holds_a_silent_running_service_but_not_a_retry() {
        use HealthProbe::NoAnswer;
        let mut lifecycle = Lifecycle { owner: true, ..Lifecycle::default() };
        for _ in 0..3 {
            lifecycle.failed(0);
        }
        for now in [0, 40, 80, 299] {
            assert_eq!(lifecycle.step(now, NoAnswer, JobState::Running, false), RecoveryAction::Wait, "at {now}");
        }
        assert_eq!(lifecycle.step(300, NoAnswer, JobState::Running, false), RecoveryAction::Restart);
        lifecycle.retry();
        assert_eq!(lifecycle.step(301, NoAnswer, JobState::Running, false), RecoveryAction::Restart);
        assert_eq!(lifecycle.step(302, NoAnswer, JobState::Running, false), RecoveryAction::Wait);
    }

    #[test]
    fn without_an_owner_record_failures_do_not_back_off() {
        let mut lifecycle = Lifecycle::default();
        for now in [0, 20, 40, 60] {
            assert_eq!(lifecycle.step(now, HealthProbe::Refused, JobState::NotLoaded, false), RecoveryAction::Install);
            lifecycle.failed(now);
        }
        assert!(!lifecycle.failing());
    }

    #[test]
    fn maintenance_ends_by_itself() {
        use std::time::Duration;
        let s = Duration::from_secs;
        assert!(!maintenance_wait_over(s(179), false));
        assert!(maintenance_wait_over(s(180), false));
        assert!(!maintenance_wait_over(s(599), true), "a live old transaction gets up to ten minutes");
        assert!(maintenance_wait_over(s(600), true));
        // A plain maintenance ends when its connection drops.
        assert!(connection_maintenance_over(s(1), Some(false), false, false, None));
        assert!(connection_maintenance_over(s(1), Some(false), true, false, None));
        // An open connection whose transaction is still in flight: up to the hard cap.
        assert!(!connection_maintenance_over(s(300), Some(true), true, false, None));
        assert!(connection_maintenance_over(s(600), Some(true), true, false, None));
        // An open connection with no transaction left: the three-minute limit.
        assert!(!connection_maintenance_over(s(179), Some(true), false, false, None));
        assert!(connection_maintenance_over(s(180), Some(true), false, false, None));
        // Before the connection is published: the limit.
        assert!(!connection_maintenance_over(s(10), None, false, false, None));
        assert!(connection_maintenance_over(s(180), None, true, false, None));
        // An adoption hand-off survives the drop and the short limit, up to the hard cap.
        assert!(!connection_maintenance_over(s(10), Some(false), false, true, None));
        assert!(!connection_maintenance_over(s(300), Some(false), false, true, None));
        assert!(!connection_maintenance_over(s(300), None, false, true, None));
        assert!(connection_maintenance_over(s(600), Some(false), false, true, None));
        // A live helper parent holds maintenance through a drop, until ten minutes after it
        // launched this process.
        assert!(!connection_maintenance_over(s(5), Some(false), false, false, Some(s(200))));
        assert!(!connection_maintenance_over(s(400), None, false, false, Some(s(599))));
        assert!(connection_maintenance_over(s(5), Some(false), false, false, Some(s(600))));
        // A relaunch is dropped at exit only while maintenance holds and nothing committed it.
        assert!(!relaunch_on_exit(true, true, false), "an old helper owns a maintenance exit");
        assert!(relaunch_on_exit(true, true, true), "a swapped bundle's relaunch is never dropped");
        assert!(relaunch_on_exit(false, true, false));
        assert!(!relaunch_on_exit(false, false, true));
        assert!(connection_maintenance_accepted(false));
        assert!(!connection_maintenance_accepted(true));
        // Old update folders: kept while they may be running, never past the hard limit idle.
        assert!(leftover_in_flight(false, s(599)));
        assert!(!leftover_in_flight(false, s(600)), "idle ten minutes: a leftover, running job or not");
        assert!(!leftover_in_flight(true, s(1)));
        // A plan held only on the connection (the wire `adoption-reconnect` frame) counts as an
        // adoption: when the service drops that connection, maintenance is not ended.
        assert!(adoption_held(false, true));
        assert!(adoption_held(true, false));
        assert!(!adoption_held(false, false));
        assert!(!connection_maintenance_over(s(2), Some(false), false, adoption_held(false, true), None));
        assert!(connection_maintenance_over(s(2), Some(false), false, adoption_held(false, false), None));
    }

    #[test]
    fn every_service_failure_page_offers_the_apps_own_update_and_the_download() {
        let install = Url::parse("tauri://localhost/action/install-latest").unwrap();
        assert_eq!(shell_action_url(&install), Some(ShellAction::InstallLatest));
        assert_eq!(shell_action_url(&Url::parse("tauri://localhost/action/install-latest?v=1").unwrap()), None);
        let mut page = MainPage::default();
        page.finished(Url::parse("tauri://localhost/").unwrap());
        for state in SERVICE_FAILURE_PAGES {
            page.shell_state(state);
            assert!(page.allows_shell_action(ShellAction::InstallLatest), "{state}");
            assert!(page.allows_shell_action(ShellAction::Download), "{state}");
        }
        for state in ["stuck", "protocol", "foreign", "outdatedService", "sessionExpired", "unavailable", "startFailed", "takeoverFailed", "install"] {
            assert!(SERVICE_FAILURE_PAGES.contains(&state), "{state}");
        }
        // The previous updater's progress pages offer the download, never a second update.
        for state in DOWNLOAD_ONLY_PAGES {
            page.shell_state(state);
            assert!(page.allows_shell_action(ShellAction::Download), "{state}");
            assert!(!page.allows_shell_action(ShellAction::InstallLatest), "{state}");
        }
        // Pages that are not failures keep their own actions only.
        for state in ["starting", "welcome", "consent", "existing", "relink", "permission", "takeover", "takeoverProgress"] {
            page.shell_state(state);
            assert!(!page.allows_shell_action(ShellAction::InstallLatest), "{state}");
            assert!(!page.allows_shell_action(ShellAction::Download), "{state}");
        }
    }

    #[test]
    fn an_old_helpers_launch_ends_when_the_helper_exits_or_after_three_minutes() {
        use std::time::Duration;
        use LaunchMaintenance::*;
        assert_eq!(launch_maintenance_end(true, 400, 400, Duration::from_secs(10)), Continue);
        assert_eq!(launch_maintenance_end(true, 400, 1, Duration::from_secs(10)), End("the helper exited"));
        // The helper is still the parent: it is waited for, up to the hard limit.
        assert_eq!(launch_maintenance_end(true, 400, 400, Duration::from_secs(180)), Continue);
        assert_eq!(launch_maintenance_end(true, 400, 400, Duration::from_secs(599)), Continue);
        assert_eq!(launch_maintenance_end(true, 400, 400, Duration::from_secs(600)), End("ten minutes passed"));
        assert_eq!(launch_maintenance_end(false, 400, 1, Duration::from_secs(1)), Over);
        // The helper was already gone at setup (parent 1): the short limit only.
        assert_eq!(launch_maintenance_end(true, 1, 1, Duration::from_secs(179)), Continue);
        assert_eq!(launch_maintenance_end(true, 1, 1, Duration::from_secs(180)), End("three minutes passed"));
    }

    #[test]
    fn try_again_is_offered_only_by_the_stuck_page() {
        let url = Url::parse("tauri://localhost/action/retry-service").unwrap();
        assert_eq!(shell_action_url(&url), Some(ShellAction::RetryService));
        assert_eq!(shell_action_url(&Url::parse("tauri://localhost/action/retry-service?x=1").unwrap()), None);
        let mut page = MainPage::default();
        for (state, allowed) in [("stuck", true), ("starting", false), ("relink", false)] {
            page.shell_state(state);
            assert_eq!(page.allows_shell_action(ShellAction::RetryService), allowed, "{state}");
        }
    }

    #[test]
    fn without_an_owner_record_silence_from_an_unloaded_job_still_waits() {
        let mut lifecycle = Lifecycle::default();
        for now in [0, 30, 60] {
            for health in [HealthProbe::NoAnswer, HealthProbe::Unreachable] {
                assert_eq!(lifecycle.step(now, health, JobState::NotLoaded, false), RecoveryAction::Wait);
            }
        }
        // ready() keeps who owns the installation.
        lifecycle.owner = true;
        lifecycle.ready();
        assert!(lifecycle.owner);
    }
}

/** The signed disposable fixture can queue the existing choice for one fixed release pair. */
#[cfg(any(test, feature = "ota-fixture"))]
pub fn fixture_continue_old_service(gate: ServiceGate, app: &str, live_service: Option<&str>, permitted: bool) -> bool {
    permitted && gate == ServiceGate::ExplainOlder && app == "0.2.4" && live_service == Some("0.2.3")
}

#[cfg(any(test, feature = "ota-fixture"))]
pub fn queue_fixture_old_service_choice(slot: &mut Option<ShellAction>) -> bool {
    if slot.is_some() { return false; }
    *slot = Some(ShellAction::ContinueOldService);
    true
}

pub fn connection_retry_delay(
    normal: std::time::Duration,
    waiting_for_service_choice: bool,
) -> std::time::Duration {
    if waiting_for_service_choice {
        normal.max(std::time::Duration::from_secs(30))
    } else {
        normal
    }
}

// Selection is kept pure so consent and explicit overrides can be tested together.
pub fn cli_choice(
    pacer_bin: Option<&Path>,
    bundled: Option<&Path>,
    external: Option<&Path>,
    consented: bool,
    keep: bool,
    remembered: bool,
) -> (Option<PathBuf>, Option<PathBuf>) {
    let selected = pacer_bin.or_else(|| {
        if keep || remembered {
            external
        } else if consented {
            bundled.or(external)
        } else {
            external
        }
    });
    let install = selected.filter(|selected| Some(*selected) == bundled);
    (
        selected.map(Path::to_path_buf),
        install.map(Path::to_path_buf),
    )
}

pub fn bundled_shell(current: Option<&Url>) -> bool {
    current.is_some_and(|url| {
        url.scheme() == "tauri"
            && url.host_str() == Some("localhost")
            && url.username().is_empty()
            && url.password().is_none()
            && url.port().is_none()
            && matches!(url.path(), "" | "/" | "/index.html")
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Onboarding {
    Welcome,
    Consent,
    Existing,
    Ready,
}

pub fn onboarding(
    consented: bool,
    external_cli: Option<&str>,
    keep_remembered: bool,
    bundled: bool,
) -> Onboarding {
    if bundled && !consented {
        match external_cli {
            None => Onboarding::Welcome,
            Some(_) if !keep_remembered => Onboarding::Existing,
            _ => Onboarding::Ready,
        }
    } else {
        Onboarding::Ready
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShellAction {
    Begin,
    Consent { path: bool },
    UseApp,
    KeepMine,
    Relink,
    Download,
    ContinueOldService,
    TakeoverDismiss,
    /// From the restored outcome: acknowledge it and review the offer again.
    TakeoverRetry,
    TakeoverConfirm { relink: bool },
    /// "Try again" on the page that shows why the service did not start.
    RetryService,
    /// "Install the latest version": the app's own update, from a page shown while the
    /// service is down or unusable (ADR 0034).
    InstallLatest,
}

/// Where "Download the latest version" goes from a bundled page.
pub const LATEST_RELEASE_URL: &str = "https://github.com/lamtuanvu/pacer/releases/latest";

/// Bundled pages shown when the service is down, unusable or not this app's. Each offers
/// the app's own update and the download, which need no service (ADR 0034 decision 4).
pub const SERVICE_FAILURE_PAGES: [&str; 13] = [
    "stuck",
    "unavailable",
    "startFailed",
    "sessionExpired",
    "protocol",
    "oldService",
    "oldApp",
    "outdatedService",
    "unverifiedService",
    "foreign",
    "incomplete",
    // The takeover could not put the previous service back; it holds the app until a fix ships.
    "takeoverFailed",
    // The command-line tool is missing.
    "install",
];

/// The previous updater's progress pages, which an older service can still show. An update is
/// not started under a step that may still be running, but the download is always offered.
pub const DOWNLOAD_ONLY_PAGES: [&str; 2] = ["installing", "rollingBack"];

/// Maintenance whose owner is gone holds an update at most this long.
pub const LAUNCH_MAINTENANCE_LIMIT: std::time::Duration = std::time::Duration::from_secs(180);

/// No maintenance holds an update or the app's own lifecycle longer than this, even while
/// the old transaction that set it still looks alive.
pub const MAINTENANCE_HARD_LIMIT: std::time::Duration = std::time::Duration::from_secs(600);

/// Whether a wait on maintenance is over: after `LAUNCH_MAINTENANCE_LIMIT` once whatever set
/// it is gone, and after `MAINTENANCE_HARD_LIMIT` in any case.
pub fn maintenance_wait_over(elapsed: std::time::Duration, owner_alive: bool) -> bool {
    maintenance_wait_over_within(elapsed, owner_alive, LAUNCH_MAINTENANCE_LIMIT, MAINTENANCE_HARD_LIMIT)
}
/// `maintenance_wait_over` with the two limits given (tests shorten them).
pub fn maintenance_wait_over_within(
    elapsed: std::time::Duration,
    owner_alive: bool,
    limit: std::time::Duration,
    hard: std::time::Duration,
) -> bool {
    elapsed >= hard || (elapsed >= limit && !owner_alive)
}

/// Whether maintenance held by the native connection ends by itself.
/// - `helper`: how long ago the old helper launched this process, while it is verifiably
///   still alive (still this process's parent). It may still roll the bundle back, so it is
///   waited for whatever the connection does, up to `MAINTENANCE_HARD_LIMIT` from its launch.
/// - `adoption`: an adoption plan is held. The hand-off drops the connection on purpose and
///   may take minutes, so it gets the hard limit, counted from its latest `adoption-reconnect`.
/// - Otherwise a dropped connection (`alive == Some(false)`) ends a plain `maintenance` at
///   once, since nothing can send its `resume` any more. An open connection whose transaction
///   is still in flight (`in_flight`) gets the hard limit; anything else the launch limit.
pub fn connection_maintenance_over(
    elapsed: std::time::Duration,
    alive: Option<bool>,
    in_flight: bool,
    adoption: bool,
    helper: Option<std::time::Duration>,
) -> bool {
    if let Some(helper) = helper {
        return helper >= MAINTENANCE_HARD_LIMIT;
    }
    if adoption {
        return elapsed >= MAINTENANCE_HARD_LIMIT;
    }
    match alive {
        Some(false) => true,
        Some(true) => maintenance_wait_over(elapsed, in_flight),
        None => maintenance_wait_over(elapsed, false),
    }
}

/// Whether an old updater's transaction folder may still be in use, so leftover cleanup
/// leaves it: its journal is not terminal and its files changed less than
/// `MAINTENANCE_HARD_LIMIT` ago. Past that it is a leftover, even if its recovery job still
/// runs (a hung job must not keep it forever), so cleanup never waits forever.
pub fn leftover_in_flight(finished: bool, age: std::time::Duration) -> bool {
    !finished && age < MAINTENANCE_HARD_LIMIT
}

/// An adoption hand-off is held, whether the shell holds its plan or only the connection does.
pub fn adoption_held(shell_plan: bool, connection_plan: bool) -> bool {
    shell_plan || connection_plan
}

/// At exit, a scheduled relaunch runs unless maintenance still holds: then an old helper owns
/// this process and starts the next one itself. A maintenance wait that timed out clears the
/// flag first, so the update's own relaunch runs.
pub fn relaunch_on_exit(maintenance: bool, scheduled: bool, committed: bool) -> bool {
    scheduled && (committed || !maintenance)
}

/// Whether a `maintenance` or `adoption-reconnect` from the native connection is taken.
/// Once this app's own update has swapped the bundle its relaunch is committed: a late
/// frame from an old transaction must not drop it.
pub fn connection_maintenance_accepted(relaunch_committed: bool) -> bool {
    !relaunch_committed
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LaunchMaintenance {
    /// Something else already ended it.
    Over,
    Continue,
    End(&'static str),
}

/// Whether an old helper's launch is over: the helper that started this process exited
/// (its parent changed) or `MAINTENANCE_HARD_LIMIT` passed. While the helper lives it may
/// still roll the bundle back, so a stuck helper is waited for, but never without a limit.
pub fn launch_maintenance_end(
    active: bool,
    parent: i32,
    parent_now: i32,
    elapsed: std::time::Duration,
) -> LaunchMaintenance {
    if !active {
        LaunchMaintenance::Over
    } else if parent_now != parent {
        LaunchMaintenance::End("the helper exited")
    } else if parent <= 1 {
        // The helper was already gone when this process looked: nothing can roll the
        // bundle back from under it, so only the short limit applies.
        if elapsed >= LAUNCH_MAINTENANCE_LIMIT {
            LaunchMaintenance::End("three minutes passed")
        } else {
            LaunchMaintenance::Continue
        }
    } else if elapsed >= MAINTENANCE_HARD_LIMIT {
        // The helper is still this process's parent, so it may still restore the bundle:
        // wait for it, but never past the hard limit.
        LaunchMaintenance::End("ten minutes passed")
    } else {
        LaunchMaintenance::Continue
    }
}

/// A takeover token is 32 random bytes in lowercase hex.
fn valid_takeover_token(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// The token a takeover sentinel carries; its format is checked by `shell_action_url`.
pub fn takeover_token(url: &Url) -> Option<String> {
    url.query_pairs().find(|(key, _)| key == "token").map(|(_, value)| value.into_owned())
}

/// The bundled pages that may carry a takeover token, and what each permits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TakeoverPage {
    /// The offer: confirm or dismiss.
    Offer,
    /// The restored outcome: continue with the current service, or review
    /// the offer again.
    Restored,
}

pub fn takeover_page(current: Option<&Url>) -> Option<TakeoverPage> {
    if !bundled_shell(current) {
        return None;
    }
    match current?.query() {
        Some("state=takeover") => Some(TakeoverPage::Offer),
        Some("state=takeoverRestored") => Some(TakeoverPage::Restored),
        _ => None,
    }
}

/// Authority of the main window's document. `current` is the last finished
/// load and is cleared when a new document starts loading, so a document in
/// flight never inherits the previous page's authority. A takeover token is
/// issued only to the bundled takeover page and is single use. It is bound to
/// the candidate the page shows: re-renders of the same candidate keep it, so
/// a click during a render is not lost, and a new candidate gets a new token.
#[derive(Default)]
pub struct MainPage {
    current: Option<Url>,
    takeover: Option<TakeoverToken>,
    shell_state: Option<String>,
}
struct TakeoverToken {
    token: String,
    page: TakeoverPage,
    candidate: Option<String>,
}
impl MainPage {
    /// A shell state is not a document navigation. Tokens still follow that state.
    pub fn shell_state(&mut self, state: &str) {
        if self.shell_state.as_deref()!=Some(state) { self.takeover=None; }
        self.shell_state=Some(state.into());
    }
    pub fn allows_shell_action(&self, action: ShellAction) -> bool {
        matches!((self.shell_state.as_deref(),action),
            (Some("welcome"),ShellAction::Begin)
            | (Some("consent"),ShellAction::Consent{..})
            | (Some("existing"),ShellAction::UseApp | ShellAction::KeepMine)
            | (Some("relink"),ShellAction::Relink)
            | (Some("outdatedService" | "unverifiedService"),ShellAction::ContinueOldService)
            | (Some("stuck"),ShellAction::RetryService))
            || (matches!(action, ShellAction::Download | ShellAction::InstallLatest)
                && self.shell_state.as_deref().is_some_and(|page| SERVICE_FAILURE_PAGES.contains(&page)))
            || (action == ShellAction::Download
                && self.shell_state.as_deref().is_some_and(|page| DOWNLOAD_ONLY_PAGES.contains(&page)))
    }
    pub fn in_shell_state(&self, state: &str) -> bool { self.shell_state.as_deref()==Some(state) }
    pub fn takeover_page(&self) -> Option<TakeoverPage> {
        if !bundled_shell(self.current.as_ref()) { return None; }
        match self.shell_state.as_deref() {
            Some("takeover")=>Some(TakeoverPage::Offer),
            Some("takeoverRestored")=>Some(TakeoverPage::Restored),
            Some(_)=>None,
            None=>takeover_page(self.current.as_ref()),
        }
    }
    pub fn current(&self) -> Option<&Url> {
        self.current.as_ref()
    }
    /// A finished load of `url` becomes the current document.
    pub fn finished(&mut self, url: Url) {
        self.current = Some(url);
        self.takeover = None;
    }
    /// An allowed main-frame navigation to `url`. Any navigation ends the
    /// takeover token; only a same-document fragment change keeps `current`.
    pub fn navigating(&mut self, url: &Url) {
        self.takeover = None;
        let same_document = self.current.as_ref().is_some_and(|current| {
            let mut a = current.clone();
            let mut b = url.clone();
            a.set_fragment(None);
            b.set_fragment(None);
            a == b
        });
        if !same_document {
            self.current = None;
        }
    }
    /// A new document started loading.
    pub fn started(&mut self) {
        self.current = None;
        self.takeover = None;
    }
    /// The token to inject into the current bundled takeover page showing
    /// `candidate`: the unused token already issued for it, or `fresh`.
    pub fn issue_takeover_token(&mut self, candidate: Option<&str>, fresh: String) -> Option<String> {
        let Some(page) = self.takeover_page() else {
            self.takeover = None;
            return None;
        };
        if let Some(issued) = self.takeover.as_ref().filter(|t| t.page == page && t.candidate.as_deref() == candidate) {
            return Some(issued.token.clone());
        }
        self.takeover = None;
        if !valid_takeover_token(&fresh) {
            return None;
        }
        self.takeover = Some(TakeoverToken { token: fresh.clone(), page, candidate: candidate.map(str::to_owned) });
        Some(fresh)
    }
    pub fn revoke_takeover_token(&mut self) {
        self.takeover = None;
    }
    /// Consumes the token. Accepts `action` only when the sentinel carries the
    /// token issued to the current takeover page, that page permits it, and
    /// the shell still holds the candidate the token was issued for.
    pub fn authorize_takeover(&mut self, url: &Url, action: ShellAction, candidate: Option<&str>) -> bool {
        let Some(issued) = self.takeover.take() else { return false };
        let permitted = match action {
            ShellAction::TakeoverConfirm { .. } => issued.page == TakeoverPage::Offer,
            ShellAction::TakeoverDismiss => true,
            ShellAction::TakeoverRetry => issued.page == TakeoverPage::Restored,
            _ => false,
        };
        permitted
            && self.takeover_page() == Some(issued.page)
            && issued.candidate.as_deref() == candidate
            && takeover_token(url).is_some_and(|presented| presented == issued.token)
    }
}

pub fn onboarding_back(url: &Url, current: Option<&Url>) -> bool {
    url.as_str() == "tauri://localhost/index.html?state=welcome" && bundled_shell(current)
}

pub fn shell_action_url(url: &Url) -> Option<ShellAction> {
    if url.scheme() != "tauri"
        || url.host_str() != Some("localhost")
        || !url.username().is_empty()
        || url.password().is_some()
        || url.port().is_some()
        || url.fragment().is_some()
    {
        return None;
    }
    if url.path() == "/action/consent" {
        return match url.query() {
            Some("path=0") => Some(ShellAction::Consent { path: false }),
            Some("path=1") => Some(ShellAction::Consent { path: true }),
            _ => None,
        };
    }
    if matches!(url.path(), "/action/takeover-confirm" | "/action/takeover-dismiss" | "/action/takeover-retry") {
        let query = url.query()?;
        let (rest, token) = query.rsplit_once("token=")?;
        if !valid_takeover_token(token) {
            return None;
        }
        return match (url.path(), rest) {
            ("/action/takeover-confirm", "relink=0&") => Some(ShellAction::TakeoverConfirm { relink: false }),
            ("/action/takeover-confirm", "relink=1&") => Some(ShellAction::TakeoverConfirm { relink: true }),
            ("/action/takeover-dismiss", "") => Some(ShellAction::TakeoverDismiss),
            ("/action/takeover-retry", "") => Some(ShellAction::TakeoverRetry),
            _ => None,
        };
    }
    if url.query().is_some() {
        return None;
    }
    match url.path() {
        "/action/begin" => Some(ShellAction::Begin),
        "/action/use-app" => Some(ShellAction::UseApp),
        "/action/keep-mine" => Some(ShellAction::KeepMine),
        "/action/relink" => Some(ShellAction::Relink),
        "/action/download" => Some(ShellAction::Download),
        "/action/continue-old-service" => Some(ShellAction::ContinueOldService),
        "/action/retry-service" => Some(ShellAction::RetryService),
        "/action/install-latest" => Some(ShellAction::InstallLatest),

        _ => None,
    }
}

/// Identity read from disk once at startup, then compared without using NSBundle's cache.
#[cfg(any(target_os = "macos", test))]
#[derive(Debug, PartialEq)]
pub struct BundleIdentity {
    pub executable_mtime: std::time::SystemTime,
    pub version: Option<String>,
}

#[cfg(any(target_os = "macos", test))]
pub fn bundle_identity(executable: &Path) -> std::io::Result<BundleIdentity> {
    let executable_mtime = std::fs::metadata(executable)?.modified()?;
    let contents = executable
        .parent()
        .and_then(Path::parent)
        .ok_or_else(|| std::io::Error::other("Missing bundle Contents directory"))?;
    let info =
        plist::Value::from_file(contents.join("Info.plist")).map_err(std::io::Error::other)?;
    let version = info
        .as_dictionary()
        .and_then(|info| info.get("CFBundleVersion"))
        .and_then(plist::Value::as_string)
        .map(str::to_owned);
    Ok(BundleIdentity {
        executable_mtime,
        version,
    })
}

/// Missing executable means replacement too; other read failures should be retried.
#[cfg(any(target_os = "macos", test))]
pub fn bundle_replaced(executable: &Path, started: &BundleIdentity) -> std::io::Result<bool> {
    match std::fs::metadata(executable) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(true),
        Err(error) => Err(error),
        Ok(metadata) if metadata.modified()? != started.executable_mtime => Ok(true),
        Ok(_) => Ok(bundle_identity(executable)? != *started),
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum HealthProbe {
    Refused,
    NoAnswer,
    Starting,
    Ready,
    Invalid,
    Unreachable,
}
/// Consecutive failed `/health` probes, about one per second, that end a connected session.
pub const HEALTH_STRIKES: u8 = 3;
/// Counts consecutive failed `/health` probes of a connected session. One slow reply never
/// ends the session. Nor do failures while an update or adoption transaction is in flight:
/// the service can stall while it verifies signatures, and the adoption is bound to this
/// session. A service that exits still ends the session through its event stream.
#[derive(Debug, Default)]
pub struct HealthStrikes(u8);
impl HealthStrikes {
    /// Records one probe; true when the session should end for diagnosis.
    pub fn observe(&mut self, probe: HealthProbe, transaction: bool) -> bool {
        if matches!(probe, HealthProbe::Ready | HealthProbe::Starting) {
            self.0 = 0;
            return false;
        }
        self.0 = self.0.saturating_add(1);
        self.0 >= HEALTH_STRIKES && !transaction
    }
}
/// Consecutive failures of a periodic session operation (the heartbeat, reopening the event
/// stream) that end the connected session. The core's own event loop can block for a couple of
/// seconds under load (periodic snapshot and dispatch timers), long enough
/// to miss one occasionally but not several in a row. A `sessionExpired` (401) is never a stall;
/// it always ends the session at once so the app re-signs in.
pub const SESSION_OP_STRIKES: u8 = 3;
#[derive(Debug, Default)]
pub struct SessionOpStrikes(u8);
impl SessionOpStrikes {
    /// Records one operation's outcome; true when the session should end. `Ok` resets the
    /// strike count. An `Err("sessionExpired")` always ends the session immediately; any other
    /// error tolerates up to `SESSION_OP_STRIKES - 1` consecutive misses first.
    pub fn observe(&mut self, result: &Result<(), String>) -> bool {
        match result {
            Ok(()) => { self.0 = 0; false }
            Err(message) if session_end_code(message) == "sessionExpired" => true,
            Err(_) => { self.0 = self.0.saturating_add(1); self.0 >= SESSION_OP_STRIKES }
        }
    }
}
/// Session-end reason codes that may carry an optional `: detail` suffix in logs while
/// callers still match on the stable code (`stopped`, `diagnose`, `sessionExpired`,
/// `reuseFailed`).
const SESSION_END_CODES: &[&str] = &["stopped", "diagnose", "sessionExpired", "reuseFailed"];
/// Formats a stable session-end code with an optional detail for desktop.log.
pub fn session_end(code: &str, detail: impl AsRef<str>) -> String {
    let detail = detail.as_ref().trim();
    if detail.is_empty() {
        code.to_owned()
    } else {
        format!("{code}: {detail}")
    }
}
/// The stable reason code from a session-end error (`stopped` from `stopped: …`).
pub fn session_end_code(error: &str) -> &str {
    match error.split_once(": ") {
        Some((code, _)) if SESSION_END_CODES.contains(&code) => code,
        _ => error,
    }
}
/// Terminal resume failure: identity changed or probe strikes exhausted. Not
/// reuse-eligible, so `classify_connect_error` maps it to `Recover` / full sign-in
/// even while `shell.session` is still held. Uses the same recovery copy as `stopped`.
pub fn session_reuse_failed(detail: impl AsRef<str>) -> String {
    session_end("reuseFailed", detail)
}
/// After heartbeat strikes are exhausted, map the raw op error to a reuse-eligible
/// `stopped` end. `sessionExpired` stays unchanged so full sign-in still runs.
pub fn heartbeat_terminal_error(message: String) -> String {
    if session_end_code(&message) == "sessionExpired" {
        message
    } else {
        session_end(
            "stopped",
            format!("heartbeat failed after {SESSION_OP_STRIKES} attempts: {message}"),
        )
    }
}
/// Count consecutive resume cycles that never opened a connected event stream.
/// A cycle that reached `connected` resets the count; after `SESSION_OP_STRIKES`
/// failures without a stream, resume must return `reuseFailed` (full sign-in).
pub fn observe_reuse_cycle_without_stream(cycles: &mut u8, reached_connected: bool) -> bool {
    if reached_connected {
        *cycles = 0;
        false
    } else {
        *cycles = cycles.saturating_add(1);
        *cycles >= SESSION_OP_STRIKES
    }
}
/// Outcome of a cheap reuse probe (`/v3/hello` with the existing cookie session).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionReuseProbe {
    /// Same origin and hello/owner identity as the signed-in session.
    SameIdentity,
    /// Service instance, owner or identity changed (restart, move, takeover, …).
    IdentityChanged,
    /// Cookie session rejected (401 / `sessionExpired`).
    SessionExpired,
    /// Timeout or other transient failure talking to the same origin.
    TransientFailure,
}
/// Whether to keep the cookie session or tear down and fully sign in again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionReuseDecision {
    /// Reopen the event stream and heartbeats; skip `pacer open` / exchange / snapshot / register.
    Reuse,
    /// Clear the session and run the full sign-in path.
    FullSignIn,
    /// Probe failed transiently; caller retries with strike tolerance before full sign-in.
    RetryProbe,
}
/// Transient session ends that may keep cookies when the service identity is unchanged.
pub fn session_reuse_eligible(end_reason: &str) -> bool {
    matches!(session_end_code(end_reason), "stopped" | "diagnose")
}
/// Decide whether a signed-in session may be reused after `end_reason`, given one reuse probe.
pub fn session_reuse_decision(
    end_reason: &str,
    probe: SessionReuseProbe,
) -> SessionReuseDecision {
    if !session_reuse_eligible(end_reason) {
        return SessionReuseDecision::FullSignIn;
    }
    match probe {
        SessionReuseProbe::SameIdentity => SessionReuseDecision::Reuse,
        SessionReuseProbe::TransientFailure => SessionReuseDecision::RetryProbe,
        SessionReuseProbe::SessionExpired | SessionReuseProbe::IdentityChanged => {
            SessionReuseDecision::FullSignIn
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JobState {
    NotLoaded,
    Stopped,
    Running,
    /// Loaded, but it serves another pacer home or port; never started or restarted.
    Foreign,
    Unknown,
}
#[derive(Clone, Debug, serde::Serialize)]
pub struct Diagnosis {
    pub page: &'static str,
    pub path: Option<String>,
    pub error: Option<String>,
    pub rc: Option<String>,
    #[serde(rename = "onPath")]
    pub on_path: Option<bool>,
    pub installed: Option<String>,
    pub version: Option<String>,
    pub port: Option<u16>,
    #[serde(rename = "appPort")]
    pub app_port: Option<u16>,
}
const SHELL_DELIVER: &str = include_str!("../../ui/shell-deliver.js");
/// The script that hands `payload` (JSON) to the bundled shell's `function`, also
/// when the document reports loaded before its deferred shell script has run.
pub fn shell_delivery(function: &str, payload: &str) -> String {
    format!("{}({}, {payload});", SHELL_DELIVER.trim_end(), serde_json::Value::from(function))
}
pub fn diagnosis(page: &'static str, path: Option<String>) -> Diagnosis {
    Diagnosis {
        page,
        path,
        error: None,
        rc: None,
        on_path: None,
        installed: None,
        version: None,
        port: None,
        app_port: None,
    }
}
/// Track an unavailable interval independently of individual retry attempts.
pub struct Startup {
    since: Option<std::time::Instant>,
    pub error: String,
}
impl Default for Startup {
    fn default() -> Self {
        Self {
            since: Some(std::time::Instant::now()),
            error: "Waiting for the local service to finish signing in".into(),
        }
    }
}
impl Startup {
    pub fn failed(&mut self, now: std::time::Instant, error: &str) {
        self.since.get_or_insert(now);
        self.error = error.into();
    }
    pub fn ready(&mut self) {
        self.since = None;
    }
    pub fn is_ready(&self) -> bool {
        self.since.is_none()
    }
    pub fn stuck(&self, now: std::time::Instant) -> bool {
        self.since.is_some_and(|since| {
            now.saturating_duration_since(since) >= std::time::Duration::from_secs(45)
        })
    }
    pub fn diagnosis(&self, now: std::time::Instant) -> Option<Diagnosis> {
        self.stuck(now).then(|| Diagnosis {
            page: "stuck",
            error: Some(self.error.clone()),
            ..diagnosis("stuck", None)
        })
    }
}

pub fn startup_error(error: &str) -> &str {
    match session_end_code(error) {
        "sessionExpired" => "The desktop sign-in session expired or was rejected",
        "starting" => "The local service is still starting",
        // reuseFailed is a resume-terminal end that falls through to full sign-in;
        // keep the same user-facing copy as a transient service outage.
        "stopped" | "diagnose" | "reuseFailed" => "The local service stopped answering",
        _ => error,
    }
}

/// Additive v2/v3 snapshot field `service.waiting { kind: "volume" | "folder", path, since }`:
/// A repo filesystem call has been outstanding for ten seconds or more. Only volume waits
/// trigger the permission page; folder waits remain visible in the app.
pub fn volume_waiting(snapshot: &Value) -> Option<String> {
    let service = snapshot
        .get("snapshot")
        .unwrap_or(snapshot)
        .get("service")?;
    let waiting = service.get("waiting")?;
    matches!(waiting["kind"].as_str(), Some("volume"))
        .then(|| waiting["path"].as_str().unwrap_or("").to_owned())
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum RecoveryAction {
    Install,
    Start,
    Restart,
    Connect,
    Wait,
    Protocol,
    Foreign,
}
/// Ordered manager actions; a failed install must not run the following start.
/// The recorded owner has one action: the bundled CLI's `service install` registers,
/// loads and restarts, so a second step would restart the service it just started.
pub fn service_steps(action: RecoveryAction, owner: bool) -> &'static [&'static str] {
    match action {
        RecoveryAction::Install | RecoveryAction::Start | RecoveryAction::Restart if owner => {
            &["install"]
        }
        RecoveryAction::Install => &["install", "start"],
        RecoveryAction::Start => &["start"],
        RecoveryAction::Restart => &["restart"],
        _ => &[],
    }
}
/// One owner schedules lifecycle actions. Timestamps are monotonic elapsed seconds.
#[derive(Default)]
pub struct Lifecycle {
    /// The app is the recorded owner (ADR 0021): a service that stays silent is
    /// reinstalled whatever its job state (ADR 0034).
    pub owner: bool,
    hung_since: Option<u64>,
    failed_probes: u32,
    next_action: u64,
    restart_delay: u64,
    /// Service actions that failed in a row; the owner backs off on them.
    failures: u32,
    /// The user asked to try again: act on the next silent probe.
    retry_now: bool,
    /// When sign-in to a service that answers health first failed, and failures since.
    unusable_since: Option<u64>,
    connect_failures: u32,
    /// No sign-in attempt before this time: a failing exchange waits like other retries.
    next_connect: u64,
    /// Reinstalls of a service that answered health but refused sign-in, since the last
    /// session. A reinstall restarts running agents, so they back off; only a session
    /// resets them.
    unusable_reinstalls: u32,
    /// No reinstall for a refused sign-in before this time.
    next_unusable: u64,
}
/// The wait after each reinstall for a refused sign-in: 5, 15, then 30 minutes.
pub const UNUSABLE_BACKOFF_SECS: [u64; 3] = [300, 900, 1800];
/// A service that answers health but refuses every sign-in for this long counts as not
/// answering: the owner reinstalls it (ADR 0034 design, part 2).
pub const UNUSABLE_SECS: u64 = 30;
/// The owner's `service install` runs at most this often, and after three failures in a
/// row only every five minutes (ADR 0034 design, part 2).
const OWNER_RETRY_SECS: u64 = 20;
const OWNER_BACKOFF_SECS: u64 = 300;
impl Lifecycle {
    pub fn step(
        &mut self,
        now: u64,
        health: HealthProbe,
        job: JobState,
        waiting: bool,
    ) -> RecoveryAction {
        use RecoveryAction::*;
        let retry_now = std::mem::take(&mut self.retry_now);
        if health == HealthProbe::Ready {
            self.failures = 0;
        }
        if waiting {
            self.hung_since = None;
            self.failed_probes = 0;
            // A permission or consent window is open: never a service action, and sign-in
            // failures while it is open do not count.
            self.unusable_since = None;
            self.connect_failures = 0;
            self.next_connect = 0;
            return if matches!(health, HealthProbe::Ready | HealthProbe::Starting) {
                Connect
            } else {
                Wait
            };
        }
        let silent = matches!(health, HealthProbe::NoAnswer | HealthProbe::Refused)
            || (self.owner && health == HealthProbe::Unreachable);
        if job == JobState::Foreign && silent {
            self.hung_since = None;
            self.failed_probes = 0;
            return Foreign;
        }
        if !silent {
            self.hung_since = None;
            self.failed_probes = 0;
        }
        if !matches!(health, HealthProbe::Ready | HealthProbe::Starting) {
            // Sign-in failures count only while the service answers health.
            self.unusable_since = None;
            self.connect_failures = 0;
            self.next_connect = 0;
        }
        match health {
            HealthProbe::Ready | HealthProbe::Starting => {
                let unusable = self
                    .unusable_since
                    .is_some_and(|since| now.saturating_sub(since) >= UNUSABLE_SECS);
                if self.owner
                    && unusable
                    && (retry_now || (now >= self.next_action && now >= self.next_unusable))
                {
                    self.unusable_since = None;
                    self.connect_failures = 0;
                    self.next_connect = 0;
                    self.next_action = now.saturating_add(OWNER_RETRY_SECS);
                    let step = (self.unusable_reinstalls as usize).min(UNUSABLE_BACKOFF_SECS.len() - 1);
                    self.unusable_reinstalls = self.unusable_reinstalls.saturating_add(1);
                    self.next_unusable = now.saturating_add(UNUSABLE_BACKOFF_SECS[step]);
                    Restart
                } else if !retry_now && now < self.next_connect {
                    Wait
                } else {
                    Connect
                }
            }
            HealthProbe::Invalid => Protocol,
            // The owner treats silence from an unloaded or unreadable job the same way;
            // a refused port there is handled at once by the arm below.
            _ if (job == JobState::Running && silent)
                || (self.owner && silent && health != HealthProbe::Refused) =>
            {
                // Require sustained failure, whether the listener is absent,
                // unresponsive, or reports a stale backend heartbeat.
                let since = *self.hung_since.get_or_insert(now);
                self.failed_probes = self.failed_probes.saturating_add(1);
                let delay = self.restart_delay.max(30);
                let sustained = self.failed_probes >= 3
                    && now.saturating_sub(since) >= delay
                    && now >= self.next_action;
                if retry_now || sustained {
                    self.hung_since = None;
                    self.failed_probes = 0;
                    self.restart_delay = (delay * 2).min(80);
                    self.next_action = now.saturating_add(self.restart_delay);
                    Restart
                } else {
                    Wait
                }
            }
            HealthProbe::Refused if now >= self.next_action => {
                self.next_action = now.saturating_add(20);
                if job == JobState::NotLoaded {
                    Install
                } else {
                    Start
                }
            }
            _ => Wait,
        }
    }
    /// A service action that finished at `now` and failed.
    pub fn failed(&mut self, now: u64) {
        if !self.owner {
            return;
        }
        self.failures = self.failures.saturating_add(1);
        let wait = if self.failures >= 3 { OWNER_BACKOFF_SECS } else { OWNER_RETRY_SECS };
        self.next_action = self.next_action.max(now.saturating_add(wait));
    }
    /// Whether the last service action failed, so its error is still the one to show.
    pub fn failing(&self) -> bool {
        self.failures > 0
    }
    /// A sign-in to a service that answered health failed at `now` without a session.
    /// The next attempt waits 2, 4, 8, 16, then 20 seconds.
    pub fn connect_failed(&mut self, now: u64) {
        self.unusable_since.get_or_insert(now);
        self.connect_failures = self.connect_failures.saturating_add(1);
        let wait = (1u64 << self.connect_failures.min(5)).min(OWNER_RETRY_SECS);
        self.next_connect = now.saturating_add(wait);
    }
    /// Waiting before the next sign-in attempt; the failed sign-in stays the error shown.
    pub fn connect_backoff(&self) -> bool {
        self.unusable_since.is_some()
    }
    /// Seconds until the next reinstall for a refused sign-in may run, while one waits.
    pub fn reinstall_wait(&self, now: u64) -> Option<u64> {
        (self.unusable_reinstalls > 0 && now < self.next_unusable).then(|| self.next_unusable - now)
    }
    /// A session was established: the service is usable, so reinstalls start over.
    pub fn signed_in(&mut self) {
        self.unusable_reinstalls = 0;
        self.next_unusable = 0;
    }
    /// The user asked to try again: forget the backoff and act at once.
    pub fn retry(&mut self) {
        self.ready();
        self.next_unusable = 0;
        self.retry_now = true;
    }
    /// Starts the clocks over. The reinstall backoff for a refused sign-in is kept: only a
    /// session (`signed_in`) or the user (`retry`) ends it.
    pub fn ready(&mut self) {
        *self = Self {
            owner: self.owner,
            retry_now: self.retry_now,
            unusable_reinstalls: self.unusable_reinstalls,
            next_unusable: self.next_unusable,
            ..Self::default()
        };
    }
}
/// A gateway outage is a disconnect once this desktop has used the service.
/// Before first connection, preserve the startup diagnosis of an unexpected responder.
pub fn health_response_for_connection(status: u16, value: &Value, previously_connected: bool) -> HealthProbe {
    if previously_connected && (500..600).contains(&status) {
        HealthProbe::NoAnswer
    } else {
        health_response(status, value)
    }
}
pub fn health_response(status: u16, value: &Value) -> HealthProbe {
    match status {
        200 => health_probe(value),
        503 => HealthProbe::NoAnswer,
        _ => HealthProbe::Invalid,
    }
}
pub fn health_probe(value: &Value) -> HealthProbe {
    if value["starting"] == true
        || value["service"]["starting"] == true
        || value["status"] == "starting"
    {
        HealthProbe::Starting
    } else if value["ok"] == true {
        HealthProbe::Ready
    } else {
        HealthProbe::Invalid
    }
}
pub fn approval_window(owner: &str, title: &str) -> Option<&'static str> {
    let owner = owner.to_ascii_lowercase();
    let title = title.to_ascii_lowercase();
    if ![
        "usernotificationcenter",
        "notificationcenter",
        "coreauthui",
        "securityagent",
        "tccd",
    ]
    .iter()
    .any(|name| owner == *name)
        || !title
            .split(|c: char| !c.is_alphanumeric())
            .any(|word| word == "pacer")
    {
        return None;
    }
    if ["removable", "external", "files", "folder", "volume"]
        .iter()
        .any(|word| title.contains(word))
    {
        Some("volume")
    } else if title.contains("notification") {
        Some("notifications")
    } else if title.contains("login") || title.contains("background") {
        Some("login")
    } else {
        None
    }
}
#[cfg(test)]
pub fn consent_window(owner: &str, title: &str) -> bool {
    approval_window(owner, title) == Some("volume")
}
pub fn launchctl_args(uid: u32, action: &str) -> Vec<String> {
    let target = format!("gui/{uid}/com.pacer.serve");
    match action {
        "print" => vec!["print".into(), target],
        "restart" => vec!["kickstart".into(), "-k".into(), target],
        _ => vec!["kickstart".into(), target],
    }
}

/// Whether the shell may start or restart the service manager's job. A job owned by another pacer is
/// never touched; on macOS an unconfirmed job is not either. On Linux, an unknown job falls back to
/// running `pacer serve` directly, which acts only on this shell's own home.
pub fn may_manage_job(job: JobState, macos: bool) -> bool {
    match job {
        JobState::Foreign => false,
        JobState::Unknown => !macos,
        _ => true,
    }
}

/// The job's own `environment = {` block from `launchctl print`. The inherited and
/// default blocks describe launchd itself, not the job.
pub fn launchd_environment(text: &str) -> Vec<(String, String)> {
    let mut vars = Vec::new();
    let mut inside = false;
    for line in text.lines() {
        if !inside {
            inside = line == "\tenvironment = {";
            continue;
        }
        if line.trim() == "}" {
            break;
        }
        if let Some((key, value)) = line.trim().split_once(" => ") {
            vars.push((key.to_owned(), value.to_owned()));
        }
    }
    vars
}

/// `Environment=` from `systemctl --user show`; assignments with spaces are double-quoted.
#[cfg_attr(target_os = "macos", allow(dead_code))]
pub fn systemd_environment(text: &str) -> Vec<(String, String)> {
    let Some(line) = text.lines().find_map(|line| line.strip_prefix("Environment=")) else {
        return Vec::new();
    };
    let mut words = Vec::new();
    let mut word = String::new();
    let (mut quoted, mut escaped) = (false, false);
    for c in line.chars() {
        match c {
            _ if escaped => {
                word.push(c);
                escaped = false;
            }
            '\\' => escaped = true,
            '"' => quoted = !quoted,
            ' ' if !quoted => {
                if !word.is_empty() {
                    words.push(std::mem::take(&mut word));
                }
            }
            _ => word.push(c),
        }
    }
    if !word.is_empty() {
        words.push(word);
    }
    words
        .into_iter()
        .filter_map(|w| w.split_once('=').map(|(k, v)| (k.to_owned(), v.to_owned())))
        .collect()
}

/// The pacer home and port a service job serves. `src/service/index.ts` always records
/// PACER_HOME and records PACER_PORT only when it differs from the default.
pub fn job_owner(env: &[(String, String)], default_home: &str) -> (String, u16) {
    let get = |key: &str| env.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str());
    let home = get("PACER_HOME").unwrap_or(default_home).to_owned();
    let port = get("PACER_PORT").and_then(|p| p.parse().ok()).unwrap_or(4317);
    (home, port)
}

pub fn same_path(a: &Path, b: &Path) -> bool {
    let canonical = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    canonical(a) == canonical(b)
}

/// The pacer home and port a service job serves.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JobOwner {
    pub home: String,
    pub port: u16,
}

/// The job's owner when it serves another pacer than this shell: a different home, or the same
/// home on a different port. `None` when the job is this shell's own.
pub fn foreign_owner(env: &[(String, String)], default_home: &str, home: &Path, port: u16) -> Option<JobOwner> {
    let (owner, owner_port) = job_owner(env, default_home);
    (!same_path(Path::new(&owner), home) || owner_port != port).then_some(JobOwner {
        home: owner,
        port: owner_port,
    })
}

/// The "foreign" page names the other pacer's folder, plus both ports when only the port differs.
pub fn foreign_diagnosis(owner: &JobOwner, home: &Path, port: u16, user_home: &str) -> Diagnosis {
    let port_only = same_path(Path::new(&owner.home), home);
    Diagnosis {
        port: port_only.then_some(owner.port),
        app_port: port_only.then_some(port),
        ..diagnosis("foreign", Some(display_home(&owner.home, user_home)))
    }
}

/// The one page a lifecycle pass shows. It follows the state, not this pass's action, so the
/// window doesn't fall back to "starting" on the `Wait` passes between gated actions. On Linux an
/// unknown job (no usable systemctl) behind a refused or silent port is started with
/// `pacer serve`, so it needs a CLI too. Other probes keep their own pages.
pub fn shell_page(
    permission: bool,
    action: RecoveryAction,
    health: HealthProbe,
    job: JobState,
    cli_found: bool,
    macos: bool,
) -> &'static str {
    let unknown_linux_job = !macos
        && job == JobState::Unknown
        && matches!(health, HealthProbe::Refused | HealthProbe::NoAnswer);
    if permission {
        "permission"
    } else if action == RecoveryAction::Foreign {
        "foreign"
    } else if !cli_found
        && (job == JobState::NotLoaded
            || unknown_linux_job
            || matches!(action, RecoveryAction::Install | RecoveryAction::Connect))
    {
        "install"
    } else {
        "starting"
    }
}

/// Bundled update explanation for a window that would otherwise say "Starting pacer…",
/// during a launch made by an old version's update helper.
/// More specific guidance (permission, install, foreign, protocol pages) always wins.
/// The result only selects copy: it never grants authority or triggers an effect.
/// - `rollingBack`: the helper launched this desktop as the old release to restore it.
/// - `installing`: the service acknowledged maintenance (installation) for this desktop.
pub fn update_page(page: &'static str, maintenance: bool, restoring: bool) -> &'static str {
    if page != "starting" {
        return page;
    }
    if restoring {
        "rollingBack"
    } else if maintenance {
        "installing"
    } else {
        page
    }
}

pub fn display_home(path: &str, home: &str) -> String {
    if home.is_empty() {
        return path.to_owned();
    }
    match path.strip_prefix(home) {
        Some("") => "~".to_owned(),
        Some(rest) if rest.starts_with('/') => format!("~{rest}"),
        _ => path.to_owned(),
    }
}

/// Shared connection owner enforces a minimum gap even if focus/IPC floods retries.
#[derive(Default)]
pub struct Reconnect {
    next: Option<std::time::Instant>,
}
impl Reconnect {
    pub fn delay(&self, now: std::time::Instant) -> std::time::Duration {
        self.next.map_or(std::time::Duration::ZERO, |next| {
            next.saturating_duration_since(now)
        })
    }
    pub fn started(&mut self, now: std::time::Instant) {
        self.next = Some(now + std::time::Duration::from_secs(1));
    }
}

pub fn session_error(status: Option<u16>) -> &'static str {
    if status == Some(401) {
        "sessionExpired"
    } else {
        "stopped"
    }
}
pub fn recovery_status(state: &str) -> &'static str {
    if matches!(state, "oldService" | "outdatedService" | "unverifiedService" | "oldApp" | "protocol") {
        "incompatible"
    } else {
        "reconnecting"
    }
}
pub fn recovery_page(error: &str) -> &'static str {
    match session_end_code(error) {
        "outdatedService" => "outdatedService",
        "unverifiedService" => "unverifiedService",
        "oldService" => "oldService",
        "oldApp" => "oldApp",
        "protocol" => "protocol",
        "sessionExpired" => "sessionExpired",
        // stopped / diagnose / reuseFailed (and anything else) → starting page.
        _ => "starting",
    }
}

/// Runtime IPC defense, in addition to the per-window remote capability grants.
pub fn command_authorized(label: &str, expected: &str, url: &Url, origin: Option<&str>) -> bool {
    label == expected
        && local_origin(url)
            .as_deref()
            .is_some_and(|o| Some(o) == origin)
}

pub fn tray_height(height: f64) -> Option<f64> {
    height.is_finite().then(|| height.clamp(120., 560.))
}

pub fn service_navigation(url: &Url, origin: Option<&str>) -> bool {
    local_origin(url)
        .as_deref()
        .is_some_and(|o| Some(o) == origin)
        && matches!(url.path(), "/app" | "/app/" | "/app/auth")
}

/// Where the bundled takeover-failed page sends the user to report the problem.
pub const RECOVERY_REPORT_URL: &str = "https://github.com/lamtuanvu/pacer/issues";

#[derive(Debug, PartialEq, Eq)]
pub enum Navigation {
    Allow,
    OpenExternal,
    Block,
}

/// Decide from the navigation target and the last completed page load. The
/// current page may be absent during startup; service sign-in must still work.
pub fn bundled_document(url: &Url, tray: bool) -> bool {
    url.scheme()=="tauri" && url.host_str()==Some("localhost")
        && url.username().is_empty() && url.password().is_none() && url.port().is_none()
        && if tray {url.path()=="/tray.html"} else {matches!(url.path(),"" | "/" | "/index.html")}
}
pub fn bundled_navigation(url: &Url, current: Option<&Url>, tray: bool) -> Navigation {
    let same = current.is_none_or(|current| {
        let mut a=current.clone();let mut b=url.clone();a.set_fragment(None);b.set_fragment(None);a==b
    });
    if bundled_document(url,tray) && same && (url.query().is_none() || (tray && url.query()==Some("compact=1"))) { Navigation::Allow }
    else if current.is_some_and(|u|bundled_document(u,tray)) && url.scheme()=="https"
        && url.host_str().is_some_and(|host| {
            let host=host.trim_end_matches('.');
            host!="localhost" && !host.ends_with(".localhost")
                && host.trim_matches(['[',']']).parse::<std::net::IpAddr>().map_or(true,|ip|match ip {
                    std::net::IpAddr::V4(ip)=>!ip.is_loopback(),
                    std::net::IpAddr::V6(ip)=>!ip.is_loopback() && !ip.to_ipv4_mapped().is_some_and(|ip|ip.is_loopback()),
                })
        }) {
        Navigation::OpenExternal
    } else { Navigation::Block }
}

pub fn main_navigation(url: &Url, current: Option<&Url>, origin: Option<&str>) -> Navigation {
    let shell_page = |url: &Url| {
        url.scheme() == "tauri"
            && url.host_str() == Some("localhost")
            && matches!(url.path(), "" | "/" | "/index.html")
    };
    if shell_page(url) || service_navigation(url, origin) {
        Navigation::Allow
    } else if (matches!(
        url.as_str(),
        "https://github.com/lamtuanvu/pacer/blob/main/docs/install.md"
            | "https://github.com/lamtuanvu/pacer/blob/main/docs/desktop-updates.md"
            | RECOVERY_REPORT_URL
    ) && current.is_some_and(shell_page))
        || external_link(url, current, origin)
    {
        Navigation::OpenExternal
    } else {
        Navigation::Block
    }
}

pub fn external_link(url: &Url, current: Option<&Url>, origin: Option<&str>) -> bool {
    url.scheme() == "https"
        && url.host_str().is_some_and(|host| {
            host != "localhost"
                && !host.ends_with(".localhost")
                && host
                    .parse::<std::net::IpAddr>()
                    .map_or(true, |ip| !ip.is_loopback())
                && host != "[::1]"
        })
        && current.is_some_and(|u| service_navigation(u, origin))
}

pub fn shell_path<'a>(output: &'a str, begin: &str, end: &str) -> Option<&'a str> {
    output
        .split_once(begin)?
        .1
        .split_once(end)
        .map(|(path, _)| path)
}

pub fn snapshot_seq(seq: u64, snapshot: &Value, reset: bool) -> u64 {
    if reset {
        snapshot["seq"].as_u64().unwrap_or(0)
    } else {
        seq
    }
}

pub fn candidates(path: &str, home: &Path) -> Vec<PathBuf> {
    let mut paths: Vec<PathBuf> = std::env::split_paths(path)
        .filter(|p| p.is_absolute())
        .map(|p| p.join("pacer"))
        .collect();
    paths.extend([
        home.join(".local/bin/pacer"),
        #[cfg(target_os = "macos")]
        PathBuf::from("/opt/homebrew/bin/pacer"),
        PathBuf::from("/usr/local/bin/pacer"),
        #[cfg(target_os = "linux")]
        PathBuf::from("/usr/bin/pacer"),
    ]);
    let mut unique = Vec::new();
    for p in paths {
        if !unique.contains(&p) {
            unique.push(p);
        }
    }
    unique
}

/// Launches pass only `--pacer-*` flags, macOS system flags (`-psn_*`, `-NS*`,
/// `-Apple*`) or a `pacer://` link. Anything else (`pacer statusline`,
/// `pacer --help`) means the desktop executable was run as the CLI.
pub fn cli_invocation(first: &str) -> bool {
    !(first.is_empty()
        || first.starts_with("--pacer-")
        || ["-psn_", "-NS", "-Apple"].iter().any(|flag| first.starts_with(flag))
        || first.starts_with("pacer://"))
}

pub fn auth_url(raw: &str) -> Result<Url, String> {
    let url = Url::parse(raw.trim()).map_err(|_| "Invalid sign-in URL")?;
    let codes: Vec<_> = url.query_pairs().collect();
    if url.scheme() != "http"
        || url.host_str() != Some("127.0.0.1")
        || url.port_or_known_default().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.path() != "/app/auth"
        // `pacer open --print` appends the app route to open (e.g. `#/` or `#/sessions/<id>`).
        || url.fragment().is_some_and(|f| !f.starts_with('/'))
        || codes.len() != 1
        || codes[0].0 != "code"
        || codes[0].1.is_empty()
    {
        return Err("Invalid local sign-in URL".into());
    }
    Ok(url)
}

pub fn local_origin(url: &Url) -> Option<String> {
    (url.scheme() == "http"
        && url.host_str() == Some("127.0.0.1")
        && url.username().is_empty()
        && url.password().is_none())
    .then(|| url.origin().ascii_serialization())
}

pub fn remembered_route(route: &str) -> String {
    let path = route.split('?').next().unwrap_or("").trim_start_matches('#');
    format!("#{}", if path.is_empty() { "/" } else { path })
}

pub fn route(raw: &str) -> Option<String> {
    let value = raw.strip_prefix('#').unwrap_or(raw);
    if let Some(id) = value.strip_prefix("/needs-you?answer=") {
        let bytes = id.as_bytes();
        let valid = bytes.len() == 22
            && &bytes[..2] == b"t-"
            && bytes[2..10].iter().all(u8::is_ascii_digit)
            && bytes[10] == b'-'
            && bytes[11..17].iter().all(u8::is_ascii_digit)
            && bytes[17] == b'-'
            && bytes[18..].iter().all(|c| matches!(*c, b'0'..=b'9' | b'a'..=b'f'));
        return valid.then(|| format!("#/needs-you?answer={id}"));
    }
    if value == "/workspace" {
        return Some("#/workspace".into());
    }
    if let Some(query) = value.strip_prefix("/workspace?") {
        let mut task = false;
        let mut panel = false;
        for part in query.split('&') {
            let (key, val) = part.split_once('=')?;
            match key {
                "task" if !task && !val.is_empty() && val.len() <= 128
                    && val.chars().all(|c| c.is_ascii_alphanumeric() || "-_".contains(c)) => task = true,
                "panel" if !panel && matches!(val, "session" | "changes" | "notes") => panel = true,
                _ => return None,
            }
        }
        return task.then(|| format!("#{value}"));
    }
    if value.contains(['%', '\\', '#', '?']) || value.contains("..") {
        return None;
    }
    let value = if value.starts_with("pacer://") {
        let url = Url::parse(value).ok()?;
        if !url.username().is_empty()
            || url.password().is_some()
            || url.port().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
        {
            return None;
        }
        format!("/{}{}", url.host_str()?, url.path())
    } else {
        value.to_owned()
    };
    if !value.starts_with('/') || value.starts_with("//") || value.contains(['#', '\\']) {
        return None;
    }
    if value == "/" || value == "/overview" {
        return Some("#/".into());
    }
    if value == "/needs-you" {
        return Some("#/needs-you".into());
    }
    let parts: Vec<_> = value.trim_matches('/').split('/').collect();
    if !matches!(parts[0], "review" | "sessions" | "settings" | "needs-you" | "tasks")
        || (parts[0] == "needs-you" && parts.len() != 1)
        || parts.len() > 3
        // Three segments: a remote host's settings, or a task opened at its answer box.
        || (parts.len() == 3
            && !(parts[0] == "settings" && parts[1] == "hosts")
            && !(parts[0] == "sessions" && parts[2] == "answer"))
        || parts.iter().any(|p| {
            p.is_empty()
                || !p
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || "-_".contains(c))
        })
    {
        return None;
    }
    Some(format!("#{}", value.trim_end_matches('/')))
}

pub fn check_hello(hello: &Value) -> Result<(), &'static str> {
    let version = hello["protocol"].as_str().ok_or("protocol")?;
    let mut parts = version.split('.');
    let major: u32 = parts
        .next()
        .and_then(|p| p.parse().ok())
        .ok_or("protocol")?;
    if parts.next().and_then(|p| p.parse::<u32>().ok()).is_none() {
        return Err("protocol");
    }
    match major {
        2 | 3 => Ok(()),
        0 | 1 => Err("oldService"),
        _ => Err("oldApp"),
    }
}

#[derive(Debug, Default, PartialEq)]
pub struct Event {
    pub id: Option<u64>,
    pub kind: String,
    pub data: String,
}
#[derive(Default)]
pub struct Sse {
    bytes: Vec<u8>,
    event: Event,
    skip_lf: bool,
}
impl Sse {
    pub fn push(&mut self, bytes: &[u8]) -> Result<Vec<Event>, &'static str> {
        self.bytes.extend_from_slice(bytes);
        if self.bytes.len() + self.event.data.len() > 2 * 1024 * 1024 {
            return Err("Event too large");
        }
        let mut out = Vec::new();
        loop {
            if self.skip_lf && !self.bytes.is_empty() {
                if self.bytes[0] == b'\n' {
                    self.bytes.remove(0);
                }
                self.skip_lf = false;
            }
            let Some(end) = self.bytes.iter().position(|b| matches!(b, b'\n' | b'\r')) else {
                break;
            };
            self.skip_lf = self.bytes[end] == b'\r';
            let line: Vec<_> = self.bytes.drain(..=end).collect();
            let line = std::str::from_utf8(&line)
                .map_err(|_| "Invalid event encoding")?
                .trim_end_matches(['\r', '\n']);
            if line.is_empty() {
                let mut event = std::mem::take(&mut self.event);
                if !event.data.is_empty() {
                    event.data.pop();
                    if event.kind.is_empty() {
                        event.kind = "message".into();
                    }
                    out.push(event);
                }
            } else if !line.starts_with(':') {
                let (key, value) = line.split_once(':').unwrap_or((line, ""));
                let value = value.strip_prefix(' ').unwrap_or(value);
                match key {
                    "id" => self.event.id = value.parse().ok(),
                    "event" => self.event.kind = value.to_owned(),
                    "data" => {
                        self.event.data.push_str(value);
                        self.event.data.push('\n');
                    }
                    _ => {}
                }
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn cli_invocation_is_anything_but_a_launch_flag_or_link() {
        for command in ["statusline", "open", "serve", "route", "--help", "-h", "--json"] {
            assert!(cli_invocation(command), "{command}");
        }
        for launch in [
            "",
            "-psn_0_12345",
            "-NSDocumentRevisionsDebugMode",
            "-AppleLanguages",
            "--pacer-relaunch-hidden",
            "--pacer-relaunch-route=#/",
            "--pacer-maintenance-launch",
            "pacer://tasks/t-0412",
        ] {
            assert!(!cli_invocation(launch), "{launch}");
        }
    }
    #[test]
    fn bundled_shell_state_keeps_document_and_binds_takeover_token() {
        let url=Url::parse("tauri://localhost/index.html").unwrap();
        let mut page=MainPage::default(); page.finished(url.clone());
        page.shell_state("takeover");
        let token="a".repeat(64);
        assert_eq!(page.issue_takeover_token(Some("candidate"),token.clone()),Some(token));
        assert_eq!(page.current(),Some(&url));
        page.shell_state("starting");
        assert!(page.issue_takeover_token(Some("candidate"),"b".repeat(64)).is_none());
    }
    #[test]
    fn tray_route_contract() {
        let cases: serde_json::Value = serde_json::from_str(include_str!("../../../test/fixtures/tray-routes.json")).unwrap();
        for raw in cases["allowed"].as_array().unwrap() {
            let raw = raw.as_str().unwrap();
            assert_eq!(super::route(raw), Some(format!("#{raw}")), "{raw}");
        }
        for raw in cases["rejected"].as_array().unwrap() {
            let raw = raw.as_str().unwrap();
            assert_eq!(super::route(raw), None, "{raw}");
        }
    }

    #[test]
    fn tray_answer_requires_an_exact_task_id() {
        let destination = "/needs-you?answer=t-20261029-153500-a0f9";
        assert_eq!(super::route(destination), Some(format!("#{destination}")));
        assert_eq!(super::route(&format!("#{destination}")), Some(format!("#{destination}")));
        for invalid in [
            "", "task-1", "t-2026102-153500-a0f9", "t-20261029-15350-a0f9",
            "t-20261029-153500-a0f", "t-20261029-153500-A0F9",
            "t-20261029-153500-a0fg", "t-20261029-153500-a0f9&repo=x",
            "t-20261029-153500-a0f9#x", "t-20261029-153500-a0f9/",
            "t-20261029-153500-a0f9?x", "t-20261029-153500-a0f9%00",
        ] {
            assert_eq!(super::route(&format!("/needs-you?answer={invalid}")), None);
            assert_eq!(super::route(&format!("#/needs-you?answer={invalid}")), None);
        }
    }

    #[test]
    fn recovery_truth_table() {
        for app in [false, true] {
            for bundled in [false, true] {
                for external in [false, true] {
                    let expected = if bundled || external { None }
                        else if app { Some("incomplete") } else { Some("install") };
                    assert_eq!(recovery_for(app, bundled, external), expected);
                }
            }
        }
    }

    #[test]
    fn relink_requires_consent_and_a_missing_app_link() {
        for consent in [false, true] {
            for keep in [false, true] {
                for bundled in [false, true] {
                    for missing in [false, true] {
                        assert_eq!(relink_needed(consent, keep, bundled, missing),
                            consent && !keep && bundled && missing);
                    }
                }
            }
        }
    }

    #[test]
    fn ota_use_app_over_a_takeover_candidate_plans_takeover_with_relink() {
        assert_eq!(
            consent_service_plan(true, true, true),
            ConsentServicePlan::Takeover
        );
    }

    #[test]
    fn ota_consent_without_replace_keeps_managed_so_existing_page_can_offer_keep_mine() {
        assert_eq!(
            consent_service_plan(true, true, false),
            ConsentServicePlan::Managed {
                replace_link: false,
                reinstall: false
            }
        );
    }

    #[test]
    fn fresh_or_non_ota_consent_keeps_managed_install() {
        assert_eq!(
            consent_service_plan(true, false, false),
            ConsentServicePlan::Managed {
                replace_link: false,
                reinstall: false
            }
        );
        assert_eq!(
            consent_service_plan(true, false, true),
            ConsentServicePlan::Managed {
                replace_link: true,
                reinstall: true
            }
        );
        assert_eq!(
            consent_service_plan(false, true, true),
            ConsentServicePlan::Managed {
                replace_link: true,
                reinstall: true
            }
        );
    }

    #[test]
    fn identity_on_install_clears_reinstall_so_a_running_job_can_connect() {
        assert!(!reinstall_after_install_error(true, "install", true));
        assert!(reinstall_after_install_error(true, "install", false));
        assert!(reinstall_after_install_error(true, "start", true));
        assert!(!reinstall_after_install_error(false, "install", true));
    }

    #[test]
    fn consent_takeover_waits_until_work_counts_are_known_and_idle() {
        assert!(consent_takeover_idle(Some(0), Some(0)));
        assert!(!consent_takeover_idle(Some(1), Some(0)));
        assert!(!consent_takeover_idle(Some(0), Some(2)));
        assert!(!consent_takeover_idle(None, Some(0)));
        assert!(!consent_takeover_idle(Some(0), None));
        assert!(consent_takeover_counts_unknown(None, Some(0)));
        assert!(consent_takeover_counts_unknown(Some(0), None));
        assert!(!consent_takeover_counts_unknown(Some(0), Some(0)));
    }

    #[test]
    fn automatic_service_move_is_claimed_once_per_launch() {
        let attempted = AtomicBool::new(false);
        assert!(claim_once_per_launch(&attempted));
        assert!(!claim_once_per_launch(&attempted));
        assert!(!claim_once_per_launch(&attempted));
    }

    fn move_input(idle: bool) -> ServiceMoveInput {
        ServiceMoveInput {
            pending_own_link_repair: false,
            pending_consent_takeover: false,
            repair_attempted: false,
            consent_attempted: false,
            dismissed: false,
            reviewing: false,
            idle,
            counts_unknown: false,
            repair_eligible: false,
            consent_authorized: false,
            candidate_present: false,
        }
    }

    #[test]
    fn use_app_intent_schedules_consent_takeover_outside_the_session_when_idle() {
        let mut input = move_input(true);
        input.consent_authorized = true;
        input.candidate_present = true;
        assert_eq!(
            service_move_decision(input),
            ServiceMoveDecision::ReadyConsentTakeover
        );
        assert_eq!(
            service_move_ready_code(ServiceMoveDecision::ReadyConsentTakeover),
            Some("consent-takeover-ready")
        );
        input.idle = false;
        assert_eq!(service_move_decision(input), ServiceMoveDecision::Defer);
    }

    #[test]
    fn desktop_owner_keep_false_without_use_app_this_launch_does_not_auto_takeover() {
        // owner=desktop + keep:false alone must not authorize automatic takeover
        // after a restart; only a UseApp click in this launch sets consent_authorized.
        let mut input = move_input(true);
        input.candidate_present = true;
        input.consent_authorized = false;
        input.pending_consent_takeover = false;
        assert_eq!(service_move_decision(input), ServiceMoveDecision::None);
    }

    #[test]
    fn unknown_work_counts_during_use_app_takeover_show_the_offer() {
        let mut input = move_input(false);
        input.consent_authorized = true;
        input.candidate_present = true;
        input.counts_unknown = true;
        assert_eq!(
            service_move_decision(input),
            ServiceMoveDecision::OfferReview
        );
    }

    #[test]
    fn dismissal_and_keep_mine_cancel_pending_automatic_moves() {
        let mut input = move_input(true);
        input.consent_authorized = true;
        input.candidate_present = true;
        input.pending_consent_takeover = true;
        input.dismissed = true;
        assert_eq!(service_move_decision(input), ServiceMoveDecision::None);
        input.dismissed = false;
        input.reviewing = true;
        assert_eq!(
            service_move_decision(input),
            ServiceMoveDecision::OfferReview
        );
    }

    #[test]
    fn own_link_repair_is_scheduled_when_eligible_and_idle() {
        let mut input = move_input(true);
        input.repair_eligible = true;
        assert_eq!(
            service_move_decision(input),
            ServiceMoveDecision::ReadyOwnLinkRepair
        );
        input.repair_attempted = true;
        assert_eq!(service_move_decision(input), ServiceMoveDecision::None);
    }

    #[test]
    fn refused_own_link_repair_is_not_ready_again_this_launch() {
        // Any non-Busy refusal ends automatic repair for the launch (claim the gate).
        let attempted = AtomicBool::new(false);
        let mut input = move_input(true);
        input.repair_eligible = true;
        assert_eq!(
            service_move_decision(input),
            ServiceMoveDecision::ReadyOwnLinkRepair
        );
        assert!(claim_once_per_launch(&attempted));
        input.repair_attempted = true;
        assert_eq!(service_move_decision(input), ServiceMoveDecision::None);
    }

    #[test]
    fn own_link_repair_busy_refusal_does_not_claim_the_launch_attempt() {
        assert!(!own_link_repair_claims_launch_attempt(true));
        assert!(own_link_repair_claims_launch_attempt(false));
        assert!(!own_link_busy_deferrals_exhausted(0));
        assert!(!own_link_busy_deferrals_exhausted(OWN_LINK_BUSY_DEFER_CAP - 1));
        assert!(own_link_busy_deferrals_exhausted(OWN_LINK_BUSY_DEFER_CAP));
        assert!(own_link_busy_deferrals_exhausted(OWN_LINK_BUSY_DEFER_CAP + 5));
    }

    #[test]
    fn service_move_ready_codes_are_recognized() {
        assert!(is_service_move_ready("own-link-repair-ready"));
        assert!(is_service_move_ready("consent-takeover-ready"));
        assert!(is_service_move_ready("owned-service-restart-ready"));
        assert!(!is_service_move_ready("takeover"));
        assert!(!is_service_move_ready("diagnose"));
    }

    #[test]
    fn managed_service_failure_log_keeps_the_underlying_cause() {
        let log = managed_service_failure_log(
            "install",
            "Native update identity could not be verified",
        );
        assert!(log.contains("install"));
        assert!(log.contains("identity could not be verified"));
    }

    #[test]
    fn relink_dismissal_is_only_from_the_local_shell() {
        let target = Url::parse("tauri://localhost/index.html?state=starting").unwrap();
        let shell = Url::parse("tauri://localhost/index.html?state=relink").unwrap();
        let remote = Url::parse("http://127.0.0.1:4317/app/").unwrap();
        assert!(dismiss_relink(&target, Some(&shell)));
        assert!(!dismiss_relink(&target, Some(&remote)));
        assert!(!dismiss_relink(&target, None));
        assert!(!dismiss_relink(&shell, Some(&shell)));
    }

    #[test]
    fn live_service_release_is_compared_with_desktop_release() {
        use ServiceRelease::*;
        assert_eq!(service_release("0.10.0", Some("0.10.0")), Matched);
        assert_eq!(service_release("0.10.0", Some("0.9.0")), Older);
        assert_eq!(service_release("0.10.0", Some("0.11.0")), Newer);
        assert_eq!(service_release("0.10.0", None), Unknown);
        assert_eq!(service_release("0.10.0", Some("broken")), Unknown);
        assert_eq!(service_release("0.10.0", Some("0.10.0-beta.1")), Unknown);
        assert_eq!(service_release("broken", Some("0.9.0")), Unknown);
        assert_eq!(display_service_release(Some("0.9.0")), "0.9.0");
        assert_eq!(display_service_release(None), "Unknown");
        assert_eq!(display_service_release(Some("0.9.0\nUpdate now")), "Unknown");
        assert_eq!(display_service_release(Some(&"9".repeat(200))), "Unknown");
    }

    #[test]
    fn live_service_gate_needs_ack_for_exact_release_and_rechecks_after_change() {
        use ServiceGate::*;
        assert_eq!(service_gate("0.10.0", Some("0.9.0"), None), ExplainOlder);
        assert_eq!(service_gate("0.10.0", Some("0.9.0"), Some("0.9.0")), Open);
        assert_eq!(service_gate("0.10.0", Some("0.8.0"), Some("0.9.0")), ExplainOlder);
        assert_eq!(service_gate("0.10.0", Some("0.10.0"), None), Open);
        assert_eq!(service_gate("0.10.0", Some("bad"), None), ExplainUnknown);
        assert_eq!(service_gate("0.10.0", Some("bad"), Some("bad")), Open);
        assert_eq!(service_gate("0.10.0", None, None), ExplainUnknown);
        assert_eq!(service_gate("0.10.0", None, Some("")), Open);
    }

    #[test]
    fn disposable_old_service_choice_is_one_exact_gate_and_release_pair() {
        use ServiceGate::*;
        assert!(fixture_continue_old_service(ExplainOlder, "0.2.4", Some("0.2.3"), true));
        for (gate, app, service, permitted) in [
            (ExplainOlder, "0.2.4", Some("0.2.3"), false),
            (ExplainOlder, "0.2.4", Some("0.2.2"), true),
            (ExplainOlder, "0.2.5", Some("0.2.3"), true),
            (ExplainUnknown, "0.2.4", Some("0.2.3"), true),
            (Open, "0.2.4", Some("0.2.3"), true),
        ] {
            assert!(!fixture_continue_old_service(gate, app, service, permitted));
        }
        let mut pending = Some(ShellAction::Download);
        assert!(!queue_fixture_old_service_choice(&mut pending));
        assert_eq!(pending, Some(ShellAction::Download));
        pending = None;
        assert!(queue_fixture_old_service_choice(&mut pending));
        assert_eq!(pending, Some(ShellAction::ContinueOldService));
    }

    #[test]
    fn mismatch_waits_between_auth_attempts_without_slowing_normal_reconnect() {
        let normal = std::time::Duration::from_secs(1);
        assert_eq!(connection_retry_delay(normal, false), normal);
        assert_eq!(connection_retry_delay(normal, true), std::time::Duration::from_secs(30));
    }

    #[test]
    fn cli_choice_truth_table_preserves_explicit_overrides_and_consent() {
        let b = Some(Path::new("/app/pacer"));
        let e = Some(Path::new("/external/pacer"));
        let p = Some(Path::new("/override/pacer"));
        for (explicit, bundle, external, consent, keep, remembered, cli, env) in [
            (p, b, e, true, false, false, p, None),
            (p, b, e, false, false, false, p, None),
            (p, b, e, true, true, true, p, None),
            (b, b, e, true, false, false, b, b),
            (None, b, e, false, false, false, e, None),
            (None, b, None, false, false, false, None, None),
            (None, b, e, true, false, false, b, b),
            (None, b, None, true, false, false, b, b),
            (None, b, e, true, false, true, e, None),
            (None, b, e, false, false, true, e, None),
            (None, b, e, true, true, true, e, None),
            (None, b, e, true, true, false, e, None),
            (None, b, None, true, true, false, None, None),
            (None, None, e, false, false, false, e, None),
            (None, None, e, true, false, false, e, None),
            (None, None, None, false, false, false, None, None),
        ] {
            assert_eq!(
                cli_choice(explicit, bundle, external, consent, keep, remembered),
                (cli.map(Path::to_path_buf), env.map(Path::to_path_buf)),
                "explicit={explicit:?} consent={consent} keep={keep} remembered={remembered}"
            );
        }
    }

    #[test]
    fn bundled_shell_rejects_remote_pages_and_other_authorities() {
        assert!(!bundled_shell(None));
        for raw in [
            "tauri://localhost/",
            "tauri://localhost/index.html?state=consent",
        ] {
            assert!(bundled_shell(Some(&Url::parse(raw).unwrap())));
        }
        for raw in [
            "http://127.0.0.1:4317/app/",
            "tauri://other/",
            "tauri://localhost/action/begin",
            "tauri://user@localhost/",
            "tauri://localhost:123/index.html",
        ] {
            assert!(!bundled_shell(Some(&Url::parse(raw).unwrap())), "{raw}");
        }
    }

    #[test]
    fn onboarding_back_requires_a_bundled_source_and_exact_welcome_target() {
        let target = Url::parse("tauri://localhost/index.html?state=welcome").unwrap();
        let shell = Url::parse("tauri://localhost/index.html?state=consent").unwrap();
        assert!(onboarding_back(&target, Some(&shell)));
        assert!(!onboarding_back(&target, None));
        assert!(!onboarding_back(
            &target,
            Some(&Url::parse("http://127.0.0.1:4317/app/").unwrap())
        ));
        assert!(!onboarding_back(
            &Url::parse("tauri://localhost/index.html?state=consent").unwrap(),
            Some(&shell)
        ));
    }

    #[test]
    fn onboarding_requires_consent_only_for_a_new_bundled_install() {
        use Onboarding::*;
        for (consented, external, remembered, bundled, expected) in [
            (false, None, false, false, Ready),
            (false, None, true, false, Ready),
            (false, Some("/other/pacer"), false, false, Ready),
            (false, Some("/other/pacer"), true, false, Ready),
            (true, None, false, false, Ready),
            (true, None, true, false, Ready),
            (true, Some("/other/pacer"), false, false, Ready),
            (true, Some("/other/pacer"), true, false, Ready),
            (false, None, false, true, Welcome),
            (false, None, true, true, Welcome),
            (false, Some("/other/pacer"), false, true, Existing),
            (false, Some("/other/pacer"), true, true, Ready),
            (true, None, false, true, Ready),
            (true, None, true, true, Ready),
            (true, Some("/other/pacer"), false, true, Ready),
            (true, Some("/other/pacer"), true, true, Ready),
        ] {
            assert_eq!(
                onboarding(consented, external, remembered, bundled),
                expected
            );
        }
    }

    #[test]
    fn update_pages_replace_only_the_generic_starting_page() {
        assert_eq!(update_page("starting", false, false), "starting");
        assert_eq!(update_page("starting", true, false), "installing");
        // A rollback launch outranks the maintenance flag.
        assert_eq!(update_page("starting", true, true), "rollingBack");
        for page in ["permission", "foreign", "install", "oldService", "oldApp", "protocol"] {
            assert_eq!(update_page(page, true, true), page);
        }
    }

    #[test]
    fn recovery_report_link_opens_only_from_the_bundled_shell() {
        let shell = Url::parse("tauri://localhost/index.html?state=takeoverFailed").unwrap();
        let service = Url::parse("http://127.0.0.1:7432/app/").unwrap();
        let report = Url::parse(RECOVERY_REPORT_URL).unwrap();
        let origin = Some("http://127.0.0.1:7432");
        assert_eq!(
            main_navigation(&report, Some(&shell), origin),
            Navigation::OpenExternal
        );
        assert_eq!(main_navigation(&report, None, origin), Navigation::Block);
        for raw in [
            "https://github.com/lamtuanvu/pacer/issues/evil",
            "https://github.com/lamtuanvu/pacer/issues?x=1",
            "http://github.com/lamtuanvu/pacer/issues",
        ] {
            assert_eq!(
                main_navigation(&Url::parse(raw).unwrap(), Some(&shell), origin),
                Navigation::Block,
                "{raw}"
            );
        }
        // From the service app, normal external-link rules still apply.
        assert_eq!(
            main_navigation(&report, Some(&service), origin),
            Navigation::OpenExternal
        );
    }

    #[test]
    fn service_update_guide_opens_only_from_the_bundled_shell() {
        let shell = Url::parse("tauri://localhost/index.html?state=outdatedService").unwrap();
        let guide = Url::parse("https://github.com/lamtuanvu/pacer/blob/main/docs/desktop-updates.md").unwrap();
        assert_eq!(main_navigation(&guide, Some(&shell), None), Navigation::OpenExternal);
        assert_eq!(main_navigation(&guide, None, None), Navigation::Block);
        assert_eq!(main_navigation(
            &Url::parse("https://github.com/lamtuanvu/pacer/blob/main/docs/desktop-updates.md?other=1").unwrap(),
            Some(&shell), None,
        ), Navigation::Block);
    }

    const TOKEN: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    const OTHER: &str = "fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210";
    fn url(value: &str) -> Url {
        Url::parse(value).unwrap()
    }
    fn confirm(token: &str) -> Url {
        url(&format!("tauri://localhost/action/takeover-confirm?relink=1&token={token}"))
    }
    fn dismiss(token: &str) -> Url {
        url(&format!("tauri://localhost/action/takeover-dismiss?token={token}"))
    }
    const CONFIRM: ShellAction = ShellAction::TakeoverConfirm { relink: true };
    const SEEN: Option<&str> = Some("candidate-a");
    const CHANGED: Option<&str> = Some("candidate-b");

    #[test]
    fn takeover_token_is_issued_only_to_the_bundled_takeover_page_and_used_once() {
        let mut page = MainPage::default();
        assert_eq!(page.issue_takeover_token(SEEN, TOKEN.into()), None);
        page.finished(url("http://127.0.0.1:4317/app/"));
        assert_eq!(page.issue_takeover_token(SEEN, TOKEN.into()), None);
        page.finished(url("tauri://localhost/index.html?state=starting"));
        assert_eq!(page.issue_takeover_token(SEEN, TOKEN.into()), None);
        page.finished(url("tauri://localhost/index.html?state=takeover"));
        assert_eq!(page.issue_takeover_token(SEEN, "short".into()), None);
        assert_eq!(page.issue_takeover_token(SEEN, TOKEN.into()).as_deref(), Some(TOKEN));
        // A missing or mismatched token is rejected and ends the token.
        assert!(!page.authorize_takeover(&url("tauri://localhost/action/takeover-confirm?relink=1"), CONFIRM, SEEN));
        assert!(!page.authorize_takeover(&confirm(TOKEN), CONFIRM, SEEN));
        page.issue_takeover_token(SEEN, TOKEN.into());
        assert!(!page.authorize_takeover(&confirm(OTHER), CONFIRM, SEEN));
        assert!(!page.authorize_takeover(&confirm(TOKEN), CONFIRM, SEEN));
        // The issued token is accepted once.
        page.issue_takeover_token(SEEN, TOKEN.into());
        assert!(page.authorize_takeover(&confirm(TOKEN), CONFIRM, SEEN));
        assert!(!page.authorize_takeover(&confirm(TOKEN), CONFIRM, SEEN));
        page.issue_takeover_token(SEEN, TOKEN.into());
        assert!(page.authorize_takeover(&dismiss(TOKEN), ShellAction::TakeoverDismiss, SEEN));
    }

    #[test]
    fn rerender_keeps_the_token_while_the_candidate_is_unchanged() {
        // A periodic re-render must not void a click carrying the token already on the page.
        let mut page = MainPage::default();
        page.finished(url("tauri://localhost/index.html?state=takeover"));
        assert_eq!(page.issue_takeover_token(SEEN, TOKEN.into()).as_deref(), Some(TOKEN));
        assert_eq!(page.issue_takeover_token(SEEN, OTHER.into()).as_deref(), Some(TOKEN));
        assert!(page.authorize_takeover(&confirm(TOKEN), CONFIRM, SEEN));
        // Once used, the next render issues a fresh token.
        assert_eq!(page.issue_takeover_token(SEEN, OTHER.into()).as_deref(), Some(OTHER));
    }

    #[test]
    fn a_new_candidate_gets_a_new_token_and_voids_the_old_one() {
        let mut page = MainPage::default();
        page.finished(url("tauri://localhost/index.html?state=takeover"));
        page.issue_takeover_token(SEEN, TOKEN.into());
        assert_eq!(page.issue_takeover_token(CHANGED, OTHER.into()).as_deref(), Some(OTHER));
        assert!(!page.authorize_takeover(&confirm(TOKEN), CONFIRM, CHANGED));
        // A token bound to the reviewed candidate is refused once the shell holds another one,
        // even before the page is re-rendered.
        page.issue_takeover_token(SEEN, TOKEN.into());
        assert!(!page.authorize_takeover(&confirm(TOKEN), CONFIRM, CHANGED));
        page.issue_takeover_token(SEEN, TOKEN.into());
        assert!(!page.authorize_takeover(&confirm(TOKEN), CONFIRM, None));
    }

    #[test]
    fn restored_page_token_permits_continuing_or_trying_again_but_never_confirms() {
        let retry = |token: &str| url(&format!("tauri://localhost/action/takeover-retry?token={token}"));
        let mut page = MainPage::default();
        page.finished(url("tauri://localhost/index.html?state=takeoverRestored"));
        page.issue_takeover_token(SEEN, TOKEN.into());
        assert!(!page.authorize_takeover(&confirm(TOKEN), CONFIRM, SEEN));
        page.issue_takeover_token(SEEN, TOKEN.into());
        assert!(page.authorize_takeover(&dismiss(TOKEN), ShellAction::TakeoverDismiss, SEEN));
        page.issue_takeover_token(SEEN, TOKEN.into());
        assert!(page.authorize_takeover(&retry(TOKEN), ShellAction::TakeoverRetry, SEEN));
        assert!(!page.authorize_takeover(&retry(TOKEN), ShellAction::TakeoverRetry, SEEN));
        // The offer's token cannot try again: only the restored outcome offers it.
        page.finished(url("tauri://localhost/index.html?state=takeover"));
        page.issue_takeover_token(SEEN, TOKEN.into());
        assert!(!page.authorize_takeover(&retry(TOKEN), ShellAction::TakeoverRetry, SEEN));
    }

    #[test]
    fn service_navigation_after_the_takeover_page_cannot_confirm() {
        // The bundled offer finished loading and received its token.
        let mut page = MainPage::default();
        page.finished(url("tauri://localhost/index.html?state=takeover"));
        let token = page.issue_takeover_token(SEEN, TOKEN.into()).unwrap();
        // The lifecycle then navigates to the unverified service. Its document
        // runs a confirm before its own load finishes, even with a leaked token.
        let service = url("http://127.0.0.1:4317/app/auth?code=x");
        page.navigating(&service);
        assert_eq!(page.current(), None);
        assert!(!page.authorize_takeover(&confirm(&token), CONFIRM, SEEN));
        page.started();
        assert!(!page.authorize_takeover(&confirm(&token), CONFIRM, SEEN));
        // After the service page finishes, it cannot obtain a token either.
        page.finished(service);
        assert_eq!(page.issue_takeover_token(SEEN, OTHER.into()), None);
        assert!(!page.authorize_takeover(&confirm(&token), CONFIRM, SEEN));
        assert!(!page.authorize_takeover(&dismiss(&token), ShellAction::TakeoverDismiss, SEEN));
    }

    #[test]
    fn a_new_document_load_ends_the_takeover_authority() {
        let mut page = MainPage::default();
        page.finished(url("tauri://localhost/index.html?state=takeover"));
        page.issue_takeover_token(SEEN, TOKEN.into());
        page.started();
        assert_eq!(page.current(), None);
        assert!(!page.authorize_takeover(&confirm(TOKEN), CONFIRM, SEEN));
        // A fragment change keeps the document but still ends the token.
        page.finished(url("http://127.0.0.1:4317/app/#/tasks"));
        page.navigating(&url("http://127.0.0.1:4317/app/#/settings"));
        assert!(page.current().is_some());
    }

    #[test]
    fn shell_actions_accept_only_exact_local_sentinels() {
        use ShellAction::*;
        for (suffix, expected) in [
            ("begin", Begin),
            ("consent?path=0", Consent { path: false }),
            ("consent?path=1", Consent { path: true }),
            ("use-app", UseApp),
            ("keep-mine", KeepMine),
            ("relink", Relink),
            ("download", Download),
            ("continue-old-service", ContinueOldService),
            (&*format!("takeover-dismiss?token={TOKEN}"), TakeoverDismiss),
            (&*format!("takeover-retry?token={TOKEN}"), TakeoverRetry),
            (&*format!("takeover-confirm?relink=0&token={TOKEN}"), TakeoverConfirm { relink: false }),
            (&*format!("takeover-confirm?relink=1&token={TOKEN}"), TakeoverConfirm { relink: true }),
        ] {
            assert_eq!(
                shell_action_url(
                    &Url::parse(&format!("tauri://localhost/action/{suffix}")).unwrap()
                ),
                Some(expected)
            );
        }
        for url in [
            "https://localhost/action/begin",
            "tauri://other/action/begin",
            "tauri://localhost/action/consent?path=2",
            "tauri://localhost/action/consent",
            "tauri://localhost/action/consent?path=1&path=0",
            "tauri://localhost/action/consent?path=1&extra=1",
            "tauri://localhost/action/takeover-confirm",
            "tauri://localhost/action/takeover-confirm?relink=0",
            "tauri://localhost/action/takeover-confirm?relink=2",
            "tauri://localhost/action/takeover-confirm?relink=1&extra=1",
            "tauri://localhost/action/takeover-dismiss",
            "tauri://localhost/action/takeover-retry",
            "tauri://localhost/action/takeover-retry?relink=1&token=0000000000000000000000000000000000000000000000000000000000000000",
            "tauri://localhost/action/takeover-open",
            "tauri://localhost/action/takeover-dismiss?token=abc",
            "tauri://localhost/action/takeover-dismiss?token=AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
            "tauri://localhost/action/takeover-confirm?token=0000000000000000000000000000000000000000000000000000000000000000&relink=1",
            "tauri://localhost/action/takeover-confirm?relink=1&token=0000000000000000000000000000000000000000000000000000000000000000&token=0000000000000000000000000000000000000000000000000000000000000000",
            "tauri://localhost/action/unknown",
            "tauri://localhost/action/begin?extra=1",
            "tauri://localhost/action/begin#fragment",
            "tauri://user@localhost/action/begin",
            "tauri://localhost:123/action/begin",
            "tauri://localhost/action/begin/",
        ] {
            assert_eq!(shell_action_url(&Url::parse(url).unwrap()), None, "{url}");
        }
    }

    use super::*;
    use serde_json::json;
    #[test]
    fn bundle_replacement_detects_removed_executable_mtime_and_version() {
        use std::time::{Duration, SystemTime};
        let root = std::env::temp_dir().join(format!(
            "pacer-bundle-test-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let executable = root.join("pacer.app/Contents/MacOS/pacer");
        std::fs::create_dir_all(executable.parent().unwrap()).unwrap();
        let info = root.join("pacer.app/Contents/Info.plist");
        let write_version = |version: &str| {
            std::fs::write(&info, format!(
                "<plist version=\"1.0\"><dict><key>CFBundleVersion</key><string>{version}</string></dict></plist>"
            )).unwrap();
        };
        write_version("1");
        std::fs::write(&executable, "old executable").unwrap();
        let started = bundle_identity(&executable).unwrap();
        assert!(!bundle_replaced(&executable, &started).unwrap());
        write_version("2");
        assert!(bundle_replaced(&executable, &started).unwrap());
        write_version("1");
        let file = std::fs::OpenOptions::new()
            .write(true)
            .open(&executable)
            .unwrap();
        file.set_times(
            std::fs::FileTimes::new()
                .set_modified(started.executable_mtime + Duration::from_secs(10)),
        )
        .unwrap();
        assert!(bundle_replaced(&executable, &started).unwrap());
        std::fs::remove_file(&executable).unwrap();
        assert!(bundle_replaced(&executable, &started).unwrap());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn consent_detection_does_not_attribute_other_prompts_to_pacer() {
        assert!(consent_window(
            "UserNotificationCenter",
            "pacer would like to access files on a removable volume"
        ));
        assert!(!consent_window("UserNotificationCenter", ""));
        assert!(!consent_window(
            "UserNotificationCenter",
            "OtherApp would like to access files"
        ));
        assert!(!consent_window("Safari", "pacer external files"));
        assert!(!consent_window(
            "UserNotificationCenter",
            "pacer would like to access the microphone"
        ));
        assert_eq!(
            approval_window(
                "UserNotificationCenter",
                "pacer would like to send notifications"
            ),
            Some("notifications")
        );
        assert_eq!(
            approval_window("UserNotificationCenter", "Allow pacer at login"),
            Some("login")
        );
        assert_eq!(
            approval_window("UserNotificationCenter", "OtherApp notifications"),
            None
        );
    }
    #[test]
    fn one_slow_health_reply_keeps_the_session() {
        let mut strikes = HealthStrikes::default();
        assert!(!strikes.observe(HealthProbe::NoAnswer, false));
        assert!(!strikes.observe(HealthProbe::Ready, false));
        assert!(!strikes.observe(HealthProbe::NoAnswer, false));
        assert!(!strikes.observe(HealthProbe::Starting, false));
    }
    #[test]
    fn consecutive_failed_health_probes_end_the_session() {
        for probe in [HealthProbe::NoAnswer, HealthProbe::Refused, HealthProbe::Unreachable, HealthProbe::Invalid] {
            let mut strikes = HealthStrikes::default();
            for _ in 1..HEALTH_STRIKES {
                assert!(!strikes.observe(probe, false), "{probe:?}");
            }
            assert!(strikes.observe(probe, false), "{probe:?}");
            assert!(strikes.observe(probe, false), "{probe:?}");
        }
    }
    #[test]
    fn in_flight_transaction_holds_the_session_through_failed_probes() {
        let mut strikes = HealthStrikes::default();
        for _ in 0..10 {
            assert!(!strikes.observe(HealthProbe::NoAnswer, true));
        }
        // Once the transaction ends, a still-failing service ends the session at once.
        assert!(strikes.observe(HealthProbe::NoAnswer, false));
    }
    #[test]
    fn health_recovery_resets_the_strike_count() {
        let mut strikes = HealthStrikes::default();
        for _ in 1..HEALTH_STRIKES {
            assert!(!strikes.observe(HealthProbe::NoAnswer, false));
        }
        assert!(!strikes.observe(HealthProbe::Ready, false));
        for _ in 1..HEALTH_STRIKES {
            assert!(!strikes.observe(HealthProbe::NoAnswer, false));
        }
        assert!(strikes.observe(HealthProbe::NoAnswer, false));
    }
    #[test]
    fn one_missed_heartbeat_keeps_the_session() {
        let mut strikes = SessionOpStrikes::default();
        assert!(!strikes.observe(&Err("Operation failed".into())));
        assert!(!strikes.observe(&Ok(())));
        assert!(!strikes.observe(&Err("stopped".into())));
        assert!(!strikes.observe(&Err(session_end("stopped", "request timed out"))));
    }
    #[test]
    fn consecutive_missed_heartbeats_end_the_session() {
        for error in [
            "Operation failed".to_string(),
            "stopped".to_string(),
            "Invalid service response".to_string(),
            session_end("stopped", "response body timed out or failed"),
            session_end("stopped", "event stream returned non-SSE content type"),
        ] {
            let mut strikes = SessionOpStrikes::default();
            for _ in 1..SESSION_OP_STRIKES {
                assert!(!strikes.observe(&Err(error.clone())), "{error}");
            }
            assert!(strikes.observe(&Err(error.clone())), "{error}");
            // Once it has ended, staying down keeps reporting true (the caller stops polling).
            assert!(strikes.observe(&Err(error.clone())), "{error}");
        }
    }

    #[test]
    fn reuse_cycles_without_a_connected_stream_are_bounded() {
        let mut cycles = 0u8;
        for _ in 1..SESSION_OP_STRIKES {
            assert!(!observe_reuse_cycle_without_stream(&mut cycles, false));
        }
        assert!(observe_reuse_cycle_without_stream(&mut cycles, false));
        // A cycle that opened the stream resets; unbounded reconnects after a live
        // session are still allowed once (then the bound applies again).
        assert!(!observe_reuse_cycle_without_stream(&mut cycles, true));
        assert_eq!(cycles, 0);
        for _ in 1..SESSION_OP_STRIKES {
            assert!(!observe_reuse_cycle_without_stream(&mut cycles, false));
        }
        assert!(observe_reuse_cycle_without_stream(&mut cycles, false));
        let failed = session_reuse_failed(format!(
            "reused session did not stay connected after {SESSION_OP_STRIKES} attempts"
        ));
        assert_eq!(
            classify_connect_error(&failed, true),
            ConnectErrorKind::Recover
        );
    }

    #[test]
    fn client_re_register_failure_recovers_instead_of_reusing() {
        // Resume used to return bare "stopped" from ensure_registered_client, which the
        // Connect arm reclassified as TrySessionReuse → tight loop with fresh probe strikes.
        let failed = session_reuse_failed("client re-register failed: Operation failed");
        assert_eq!(session_end_code(&failed), "reuseFailed");
        assert!(!session_reuse_eligible(&failed));
        assert_eq!(
            classify_connect_error(&failed, true),
            ConnectErrorKind::Recover
        );
        assert_eq!(recovery_page(&failed), recovery_page("stopped"));
        assert_eq!(startup_error(&failed), startup_error("stopped"));
        let missing = session_reuse_failed("no registered client id");
        assert_eq!(
            classify_connect_error(&missing, true),
            ConnectErrorKind::Recover
        );
    }

    #[test]
    fn heartbeat_terminal_failure_is_reuse_eligible_stopped() {
        // After SESSION_OP_STRIKES misses, heartbeat must end with stopped+detail so the
        // Connect arm can TrySessionReuse (raw "Operation failed" would Recover / full sign-in).
        for raw in ["Operation failed", "Invalid service response", "stopped"] {
            let ended = heartbeat_terminal_error(raw.to_owned());
            assert_eq!(session_end_code(&ended), "stopped", "{raw}");
            assert!(session_reuse_eligible(&ended), "{ended}");
            assert!(
                ended.contains("heartbeat failed after"),
                "{ended} must carry the strike detail"
            );
            assert!(ended.contains(raw), "{ended}");
            assert_eq!(
                classify_connect_error(&ended, true),
                ConnectErrorKind::TrySessionReuse
            );
        }
        assert_eq!(
            heartbeat_terminal_error("sessionExpired".into()),
            "sessionExpired"
        );
        assert_eq!(
            heartbeat_terminal_error(session_end("sessionExpired", "rejected by service")),
            session_end("sessionExpired", "rejected by service")
        );
    }
    #[test]
    fn session_expired_ends_the_session_at_once() {
        let mut strikes = SessionOpStrikes::default();
        assert!(strikes.observe(&Err("sessionExpired".into())));
        assert!(strikes.observe(&Err(session_end("sessionExpired", "rejected by service"))));
    }
    #[test]
    fn session_end_keeps_a_stable_code_and_adds_detail() {
        assert_eq!(session_end("stopped", ""), "stopped");
        assert_eq!(
            session_end("stopped", "event stream open timed out after 3 attempts"),
            "stopped: event stream open timed out after 3 attempts"
        );
        assert_eq!(session_end_code("stopped"), "stopped");
        assert_eq!(
            session_end_code("stopped: event stream open timed out after 3 attempts"),
            "stopped"
        );
        assert_eq!(session_end_code("diagnose: health probes exhausted"), "diagnose");
        assert_eq!(session_end_code("sessionExpired"), "sessionExpired");
        // Ordinary errors keep their full text as the code so recovery_page still matches them.
        assert_eq!(session_end_code("Invalid service response"), "Invalid service response");
        assert_eq!(
            recovery_page("stopped: event stream open timed out after 3 attempts"),
            "starting"
        );
        assert_eq!(
            startup_error("stopped: event stream open timed out after 3 attempts"),
            "The local service stopped answering"
        );
        assert_eq!(
            recovery_page("diagnose: health probes exhausted"),
            "starting"
        );
    }
    #[test]
    fn a_success_between_misses_resets_the_strike_count() {
        let mut strikes = SessionOpStrikes::default();
        for _ in 1..SESSION_OP_STRIKES {
            assert!(!strikes.observe(&Err("Operation failed".into())));
        }
        assert!(!strikes.observe(&Ok(())));
        for _ in 1..SESSION_OP_STRIKES {
            assert!(!strikes.observe(&Err("Operation failed".into())));
        }
        assert!(strikes.observe(&Err("Operation failed".into())));
    }
    #[test]
    fn connect_error_dispatch_is_identical_for_connected_and_resume() {
        // Move-ready and version/takeover ends from a resumed session must classify
        // like the same codes from connected() — never as Recover.
        for code in [
            "own-link-repair-ready",
            "owned-service-restart-ready",
            "consent-takeover-ready",
        ] {
            assert_eq!(
                classify_connect_error(code, true),
                ConnectErrorKind::ServiceMove,
                "{code}"
            );
            assert_eq!(
                classify_connect_error(code, false),
                ConnectErrorKind::ServiceMove,
                "{code}"
            );
        }
        for code in ["outdatedService", "unverifiedService", "takeover"] {
            assert_eq!(
                classify_connect_error(code, true),
                ConnectErrorKind::WaitForUserChoice,
                "{code}"
            );
        }
        assert_eq!(
            classify_connect_error("stopped", true),
            ConnectErrorKind::TrySessionReuse
        );
        assert_eq!(
            classify_connect_error("stopped: event stream open timed out after 3 attempts", true),
            ConnectErrorKind::TrySessionReuse
        );
        assert_eq!(
            classify_connect_error("diagnose", true),
            ConnectErrorKind::TrySessionReuse
        );
        // No cookie session → transient ends recover (full sign-in) instead of reuse.
        assert_eq!(
            classify_connect_error("stopped", false),
            ConnectErrorKind::Recover
        );
        assert_eq!(
            classify_connect_error("sessionExpired", true),
            ConnectErrorKind::Recover
        );
    }

    #[test]
    fn resume_terminal_errors_recover_instead_of_reusing() {
        // (a) Errors resume returns when it decides full sign-in / exhausts probes.
        let identity = session_reuse_failed("service identity changed");
        let probes = session_reuse_failed(format!(
            "session reuse probe failed after {} attempts",
            SESSION_OP_STRIKES
        ));
        assert_eq!(
            classify_connect_error(&identity, true),
            ConnectErrorKind::Recover
        );
        assert_eq!(
            classify_connect_error(&probes, true),
            ConnectErrorKind::Recover
        );
        assert!(!session_reuse_eligible(&identity));
        assert!(!session_reuse_eligible(&probes));

        // (b) Sequence: same identity still reuses; then identity-changed and
        // exhausted probes must Recover (not TrySessionReuse) even with a session.
        assert_eq!(
            session_reuse_decision("stopped", SessionReuseProbe::SameIdentity),
            SessionReuseDecision::Reuse
        );
        assert_eq!(
            classify_connect_error("stopped", true),
            ConnectErrorKind::TrySessionReuse
        );
        assert_eq!(
            classify_connect_error(&identity, true),
            ConnectErrorKind::Recover
        );
        assert_eq!(
            classify_connect_error(&probes, true),
            ConnectErrorKind::Recover
        );

        // (c) recovery_page / startup_error match stopped.
        assert_eq!(recovery_page(&identity), recovery_page("stopped"));
        assert_eq!(recovery_page(&probes), recovery_page("stopped"));
        assert_eq!(startup_error(&identity), startup_error("stopped"));
        assert_eq!(startup_error(&probes), startup_error("stopped"));
        assert_eq!(session_end_code(&identity), "reuseFailed");
        assert_eq!(session_end_code(&probes), "reuseFailed");
    }

    #[test]
    fn session_reuse_keeps_cookies_only_for_the_same_service_identity() {
        assert!(session_reuse_eligible("stopped"));
        assert!(session_reuse_eligible("stopped: event stream open timed out after 3 attempts"));
        assert!(session_reuse_eligible("diagnose"));
        assert!(session_reuse_eligible("diagnose: health probes exhausted"));
        assert!(!session_reuse_eligible("sessionExpired"));
        assert!(!session_reuse_eligible("protocol"));
        assert!(!session_reuse_eligible("takeover"));

        assert_eq!(
            session_reuse_decision("stopped", SessionReuseProbe::SameIdentity),
            SessionReuseDecision::Reuse
        );
        assert_eq!(
            session_reuse_decision(
                "stopped: hello while listening timed out",
                SessionReuseProbe::SameIdentity
            ),
            SessionReuseDecision::Reuse
        );
        assert_eq!(
            session_reuse_decision("diagnose", SessionReuseProbe::SameIdentity),
            SessionReuseDecision::Reuse
        );
        assert_eq!(
            session_reuse_decision("stopped", SessionReuseProbe::SessionExpired),
            SessionReuseDecision::FullSignIn
        );
        assert_eq!(
            session_reuse_decision("stopped", SessionReuseProbe::IdentityChanged),
            SessionReuseDecision::FullSignIn
        );
        assert_eq!(
            session_reuse_decision("sessionExpired", SessionReuseProbe::SameIdentity),
            SessionReuseDecision::FullSignIn
        );
        assert_eq!(
            session_reuse_decision("stopped", SessionReuseProbe::TransientFailure),
            SessionReuseDecision::RetryProbe
        );
        // Repeated transient probe failures exhaust SessionOpStrikes → full sign-in at the caller.
        let mut strikes = SessionOpStrikes::default();
        let miss = Err(session_end("stopped", "session reuse probe failed"));
        for _ in 1..SESSION_OP_STRIKES {
            assert!(!strikes.observe(&miss));
        }
        assert!(strikes.observe(&miss));
    }
    #[test]
    fn automatic_lifecycle_transitions() {
        use HealthProbe::*;
        use RecoveryAction::*;
        let mut state = Lifecycle::default();
        let action = state.step(0, Refused, JobState::NotLoaded, false);
        assert_eq!(action, Install);
        assert_eq!(service_steps(action, false), &["install", "start"]);
        // A pending manager action is not duplicated on the next probe.
        assert_eq!(state.step(1, Refused, JobState::Stopped, false), Wait);
        assert_eq!(state.step(20, Refused, JobState::Stopped, false), Start);
        assert_eq!(state.step(21, Ready, JobState::Running, false), Connect);
        state.ready();
        let refused = state.step(22, Refused, JobState::Running, false);
        assert_eq!(refused, Wait);
        assert_eq!(service_steps(refused, false), &[] as &[&str]);
        assert_eq!(state.step(23, Ready, JobState::Running, false), Connect);
    }
    #[test]
    fn stale_heartbeat_obeys_failure_window_and_recovery() {
        use HealthProbe::*;
        use RecoveryAction::*;
        let stale = health_response(503, &json!({"ok":false,"backendLagS":46}));
        assert_eq!(stale, NoAnswer);
        assert_eq!(health_response(200, &json!({"ok":true})), Ready);
        let mut state = Lifecycle::default();
        assert_eq!(state.step(0, stale, JobState::Running, false), Wait);
        assert_eq!(state.step(29, Ready, JobState::Running, false), Connect);
        assert_eq!(state.step(30, stale, JobState::Running, false), Wait);
        assert_eq!(state.step(59, NoAnswer, JobState::Running, false), Wait);
        assert_eq!(state.step(60, stale, JobState::Running, false), Restart);
    }
    #[test]
    fn unanswered_service_requires_sustained_failure() {
        let mut state = Lifecycle::default();
        for now in [0, 20, 29] {
            assert_eq!(state.step(now, HealthProbe::NoAnswer, JobState::Running, false), RecoveryAction::Wait);
        }
        assert_eq!(state.step(30, HealthProbe::NoAnswer, JobState::Running, false), RecoveryAction::Restart);
    }
    #[test]
    fn restart_requires_three_failures_over_thirty_seconds() {
        use HealthProbe::*;
        use RecoveryAction::*;
        let mut state = Lifecycle::default();
        assert_eq!(state.step(0, Refused, JobState::Running, false), Wait);
        assert_eq!(state.step(29, Refused, JobState::Running, false), Wait);
        assert_eq!(state.step(30, Refused, JobState::Running, false), Restart);
        // Backoff and a new sustained failure interval apply after a restart.
        assert_eq!(state.step(31, Refused, JobState::Running, false), Wait);
        assert_eq!(state.step(60, Refused, JobState::Running, false), Wait);
        assert_eq!(state.step(91, Refused, JobState::Running, false), Restart);
    }
    #[test]
    fn successful_health_resets_the_continuous_failure_window() {
        use HealthProbe::*;
        use RecoveryAction::*;
        let mut state = Lifecycle::default();
        assert_eq!(state.step(0, Refused, JobState::Running, false), Wait);
        assert_eq!(state.step(20, Refused, JobState::Running, false), Wait);
        assert_eq!(state.step(29, Ready, JobState::Running, false), Connect);
        assert_eq!(state.step(30, Refused, JobState::Running, false), Wait);
        assert_eq!(state.step(59, Refused, JobState::Running, false), Wait);
        assert_eq!(state.step(60, Refused, JobState::Running, false), Restart);
        // Sparse probes must not turn one or two failures into a restart.
        state.ready();
        assert_eq!(state.step(100, Refused, JobState::Running, false), Wait);
        assert_eq!(state.step(200, Refused, JobState::Running, false), Wait);
    }
    #[test]
    fn waiting_snapshot_and_consent_window_prevent_restart() {
        use HealthProbe::*;
        use RecoveryAction::*;
        let snapshot = json!({"service":{"waiting":{"kind":"volume","path":"/Volumes/Drive/repo","since":"now"}}});
        assert_eq!(
            volume_waiting(&snapshot).as_deref(),
            Some("/Volumes/Drive/repo")
        );
        assert_eq!(
            volume_waiting(&json!({"snapshot":snapshot})).as_deref(),
            Some("/Volumes/Drive/repo")
        );
        assert!(volume_waiting(&json!({"service": {}})).is_none());
        assert!(volume_waiting(&json!({"service": {"waiting": {"kind": "other"}}})).is_none());
        let mut state = Lifecycle::default();
        for now in [0, 20, 80, 1000] {
            assert_eq!(state.step(now, NoAnswer, JobState::Running, true), Wait);
        }
        assert_eq!(state.step(1001, Ready, JobState::Running, false), Connect);
        let prompt = consent_window(
            "UserNotificationCenter",
            "pacer access files on external drive",
        );
        assert!(prompt);
        assert_eq!(state.step(2000, NoAnswer, JobState::Running, prompt), Wait);
    }
    #[test]
    fn launchctl_commands_use_fixed_argument_vectors() {
        assert_eq!(
            launchctl_args(501, "print"),
            vec!["print", "gui/501/com.pacer.serve"]
        );
        assert_eq!(
            launchctl_args(501, "start"),
            vec!["kickstart", "gui/501/com.pacer.serve"]
        );
        assert_eq!(
            launchctl_args(501, "restart"),
            vec!["kickstart", "-k", "gui/501/com.pacer.serve"]
        );
    }
    #[test]
    fn health_reports_starting_before_ready() {
        assert_eq!(health_probe(&json!({"ok":true})), HealthProbe::Ready);
        for value in [
            json!({"ok":true,"starting":true}),
            json!({"service":{"starting":true}}),
            json!({"status":"starting"}),
        ] {
            assert_eq!(health_probe(&value), HealthProbe::Starting);
        }
        assert_eq!(health_probe(&json!({"ok":false})), HealthProbe::Invalid);
    }
    #[test]
    fn expired_session_reenters_sign_in_and_unreachable_service_uses_shell_page() {
        assert_eq!(session_error(Some(401)), "sessionExpired");
        assert_eq!(recovery_page(session_error(Some(401))), "sessionExpired");
        assert_eq!(recovery_page(session_error(None)), "starting");
        assert_eq!(recovery_page(session_error(Some(503))), "starting");
        assert_eq!(recovery_page("oldApp"), "oldApp");
    }
    #[test]
    fn retries_are_limited_even_when_focus_or_ipc_requests_more() {
        use std::time::{Duration, Instant};
        let now = Instant::now();
        let mut retry = Reconnect::default();
        assert_eq!(retry.delay(now), Duration::ZERO);
        retry.started(now);
        for _ in 0..100 {
            assert_eq!(retry.delay(now), Duration::from_secs(1));
        }
        assert_eq!(
            retry.delay(now + Duration::from_millis(500)),
            Duration::from_millis(500)
        );
        assert_eq!(retry.delay(now + Duration::from_secs(1)), Duration::ZERO);
    }
    #[test]
    fn tray_size_is_finite_and_clamped() {
        for (height, expected) in [
            (-1., 120.),
            (0., 120.),
            (120., 120.),
            (271.5, 271.5),
            (560., 560.),
            (9999., 560.),
        ] {
            assert_eq!(tray_height(height), Some(expected));
        }
        for height in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert_eq!(tray_height(height), None);
        }
    }
    #[test]
    fn commands_require_the_designated_window_and_active_loopback_origin() {
        let origin = Some("http://127.0.0.1:7432");
        let url = Url::parse("http://127.0.0.1:7432/app/tray.html").unwrap();
        assert!(command_authorized("tray", "tray", &url, origin));
        assert!(!command_authorized("main", "tray", &url, origin));
        assert!(!command_authorized("tray", "main", &url, origin));
        assert!(!command_authorized("other", "tray", &url, origin));
        assert!(!command_authorized("tray", "tray", &url, None));
        for raw in [
            "http://127.0.0.1:7433/app/tray.html",
            "http://localhost:7432/app/tray.html",
            "https://127.0.0.1:7432/app/tray.html",
            "http://user@127.0.0.1:7432/app/tray.html",
            "tauri://localhost/index.html",
            "https://example.com/app/tray.html",
        ] {
            assert!(
                !command_authorized("tray", "tray", &Url::parse(raw).unwrap(), origin),
                "{raw}"
            );
        }
    }
    #[test]
    fn remembered_routes_drop_one_shot_queries() {
        assert_eq!(remembered_route("#/?new=task"), "#/");
        assert_eq!(remembered_route("#/tasks?filter=done"), "#/tasks");
        assert_eq!(remembered_route("#/tasks/t-1"), "#/tasks/t-1");
        assert_eq!(remembered_route("#?new=task"), "#/");
        assert_eq!(remembered_route(""), "#/");
    }

    #[test]
    fn tray_routes_use_the_shared_route_validator() {
        for raw in [
            "/",
            "/overview",
            "/needs-you",
            "/tasks",
            "/tasks/t-20261026-143834-b2c1",
            "#/review/t-123",
            "/sessions/t-123",
            "/settings/hosts/workstation",
            "/sessions/t-123/answer",
        ] {
            let normalized = route(raw).expect("supported tray destination");
            assert_eq!(route(&normalized), Some(normalized));
        }
        assert_eq!(
            route("/sessions/t-20261029-190507-4d5a/answer"),
            Some("#/sessions/t-20261029-190507-4d5a/answer".into())
        );
        for raw in [
            "/sessions/t-123/other",
            "/review/t-123/answer",
            "/settings/t-123/answer",
            "/sessions/t-123/answer/x",
            "/sessions//answer",
            "/tasks/t-123?tab=answer",
            "/sessions/t-123/answer?x=1",
        ] {
            assert!(route(raw).is_none(), "{raw}");
        }
        for retired in [
            "executors",
            "accounts",
            "strategy",
            "hosts",
            "setup",
        ] {
            assert!(route(&format!("/{retired}")).is_none());
            assert!(route(&format!("pacer://{retired}/id")).is_none());
        }
        assert_eq!(route("pacer://overview"), Some("#/".into()));
        assert_eq!(route("pacer://tasks/t-0412"), Some("#/tasks/t-0412".into()));
        for raw in [
            "javascript:alert(1)",
            "//evil.test",
            "/review/%2e%2e",
            "/review/../settings",
            "/app/tray.html",
            "/review/a?x=1",
            "/tasks/a/b",
            "/tasks/%2e%2e",
        ] {
            assert!(route(raw).is_none(), "{raw}");
        }
    }
    #[test]
    fn service_navigation_is_restricted_to_app_on_active_origin() {
        let origin = Some("http://127.0.0.1:7432");
        for path in ["/app", "/app/", "/app/auth?code=x", "/app/#/settings"] {
            assert!(service_navigation(
                &Url::parse(&format!("{}{path}", origin.unwrap())).unwrap(),
                origin
            ));
        }
        for url in [
            "http://127.0.0.1:7433/app",
            "http://localhost:7432/app",
            "http://127.0.0.1:7432/v2/hello",
        ] {
            assert!(!service_navigation(&Url::parse(url).unwrap(), origin));
        }
    }
    #[test]
    fn navigation_with_missing_current_url_allows_signin_and_blocks_external_links() {
        let origin = Some("http://127.0.0.1:7432");
        for raw in [
            "tauri://localhost/index.html",
            "http://127.0.0.1:7432/app/auth?code=test",
            "http://127.0.0.1:7432/app/#/settings",
        ] {
            assert_eq!(
                main_navigation(&Url::parse(raw).unwrap(), None, origin),
                Navigation::Allow
            );
        }
        for raw in [
            "https://example.com/",
            "https://github.com/lamtuanvu/pacer/blob/main/docs/install.md",
            "http://127.0.0.1:7433/app/auth?code=test",
            "http://127.0.0.1:7432/v3/hello",
            "file:///tmp/index.html",
        ] {
            assert_eq!(
                main_navigation(&Url::parse(raw).unwrap(), None, origin),
                Navigation::Block
            );
        }
        assert_eq!(
            main_navigation(
                &Url::parse("http://127.0.0.1:7432/app/auth?code=test").unwrap(),
                None,
                None
            ),
            Navigation::Block
        );
    }

    #[test]
    fn navigation_preserves_source_checks_for_external_links() {
        let origin = Some("http://127.0.0.1:7432");
        let shell = Url::parse("tauri://localhost/index.html").unwrap();
        let service = Url::parse("http://127.0.0.1:7432/app/").unwrap();
        let install =
            Url::parse("https://github.com/lamtuanvu/pacer/blob/main/docs/install.md").unwrap();
        let external = Url::parse("https://example.com/").unwrap();
        assert_eq!(
            main_navigation(&install, Some(&shell), origin),
            Navigation::OpenExternal
        );
        assert_eq!(
            main_navigation(&external, Some(&shell), origin),
            Navigation::Block
        );
        assert_eq!(
            main_navigation(&external, Some(&service), origin),
            Navigation::OpenExternal
        );
        assert_eq!(
            main_navigation(&external, Some(&service), None),
            Navigation::Block
        );
    }

    #[test]
    fn external_https_requires_a_service_page_and_nonlocal_target() {
        let origin = Some("http://127.0.0.1:7432");
        let current = Url::parse("http://127.0.0.1:7432/app/").unwrap();
        assert!(external_link(
            &Url::parse("https://example.com/a?x=one%20two&y=2").unwrap(),
            Some(&current),
            origin
        ));
        for url in [
            "https://127.0.0.1/app",
            "https://localhost/app",
            "https://[::1]/app",
            "http://example.com",
            "file:///tmp/x",
        ] {
            assert!(!external_link(
                &Url::parse(url).unwrap(),
                Some(&current),
                origin
            ));
        }
        assert!(!external_link(
            &Url::parse("https://example.com").unwrap(),
            None,
            origin
        ));
        assert!(!external_link(
            &Url::parse("https://example.com").unwrap(),
            Some(&current),
            None
        ));
    }
    #[test]
    fn shell_path_excludes_profile_output() {
        assert_eq!(
            shell_path(
                "banner\nBEGIN-unique/custom/bin:/usr/binEND-unique\nlogout",
                "BEGIN-unique",
                "END-unique"
            ),
            Some("/custom/bin:/usr/bin")
        );
        assert_eq!(
            shell_path("banner /bad/bin", "BEGIN-unique", "END-unique"),
            None
        );
        assert_eq!(
            shell_path("BEGIN-unique/bad/bin", "BEGIN-unique", "END-unique"),
            None
        );
    }
    #[test]
    fn reset_replaces_stale_cursor_but_normal_refresh_preserves_alerts() {
        assert_eq!(snapshot_seq(900, &json!({"seq":3}), true), 3);
        assert_eq!(snapshot_seq(3, &json!({"seq":9}), false), 3);
        let mut parser = Sse::default();
        let events = parser
            .push(b"event: reset\ndata: {}\n\nid: 901\nevent: task\ndata: {}\n\n")
            .unwrap();
        let seq = snapshot_seq(
            901,
            &json!({"seq":4}),
            events.iter().any(|e| e.kind == "reset"),
        );
        assert!(5 > seq, "next event must not be skipped after reset");
    }
    #[test]
    fn search_order() {
        let home = Path::new("/home/test");
        assert_eq!(
            candidates("/custom/bin:/usr/local/bin:/custom/bin:relative", home),
            vec![
                PathBuf::from("/custom/bin/pacer"),
                PathBuf::from("/usr/local/bin/pacer"),
                home.join(".local/bin/pacer"),
                #[cfg(target_os = "macos")]
                PathBuf::from("/opt/homebrew/bin/pacer"),
                #[cfg(target_os = "linux")]
                PathBuf::from("/usr/bin/pacer"),
            ]
        );
    }
    #[test]
    fn links() {
        assert_eq!(route("#/"), Some("#/".into()));
        assert_eq!(
            route("pacer://settings/hosts/workstation"),
            Some("#/settings/hosts/workstation".into())
        );
        assert_eq!(
            route("pacer://review/t-0412"),
            Some("#/review/t-0412".into())
        );
        assert_eq!(
            route("pacer://sessions/t-0412"),
            Some("#/sessions/t-0412".into())
        );
        for bad in [
            "https://evil.test",
            "pacer://review/%2Fetc",
            "//evil.test",
            "pacer://user@review/id",
            "pacer://review/id?x=1",
            "#/review/..",
            "/review/x#y",
        ] {
            assert!(route(bad).is_none(), "{bad}");
        }
    }
    #[test]
    fn auth_is_loopback_only() {
        assert!(auth_url("http://127.0.0.1:7432/app/auth?code=abc").is_ok());
        // What `pacer open --print` prints: the app route rides in the fragment.
        assert!(auth_url("http://127.0.0.1:4317/app/auth?code=abc#/").is_ok());
        assert!(auth_url("http://127.0.0.1:4317/app/auth?code=abc#/sessions/t-1").is_ok());
        for bad in [
            "http://localhost:7432/app/auth?code=x",
            "https://127.0.0.1/app/auth?code=x",
            "http://127.0.0.1:7432/app/auth?code=x&code=y",
            "http://u@127.0.0.1/app/auth?code=x",
            "http://127.0.0.1/app/auth?code=x#y",
        ] {
            assert!(auth_url(bad).is_err());
        }
    }
    #[test]
    fn v3_snapshot_waiting_and_sequence() {
        for kind in ["volume", "folder"] {
            let snapshot = json!({
                "protocol": "3.0.0",
                "seq": 1000000000003_u64,
                "snapshot": {
                    "service": {"waiting": {"kind": kind, "path": "/tmp/repo", "since": 1}},
                    "future": true
                }
            });
            assert_eq!(volume_waiting(&snapshot).as_deref(), (kind == "volume").then_some("/tmp/repo"));
            assert_eq!(snapshot_seq(900, &snapshot, true), 1000000000003);
            assert_eq!(snapshot_seq(1000000000002, &snapshot, false), 1000000000002);
        }
        assert!(volume_waiting(&json!({"protocol":"3.0.0","snapshot":{"service":{}}})).is_none());
    }
    #[test]
    fn gateway_health_failure_after_connection_is_reconnecting() {
        for status in [500, 502, 503, 504] {
            for body in ["<html>Bad Gateway</html>", "", r#"{"error":"gateway"}"#] {
                let value = serde_json::from_str(body).unwrap_or(Value::Null);
                let probe = health_response_for_connection(status, &value, true);
                assert_eq!(probe, HealthProbe::NoAnswer);
                let action = Lifecycle::default().step(0, probe, JobState::Unknown, false);
                assert_eq!(action, RecoveryAction::Wait);
                let page = shell_page(false, action, probe, JobState::Unknown, true, true);
                assert_eq!(recovery_status(page), "reconnecting");
            }
        }
    }
    #[test]
    fn gateway_health_before_first_connection_keeps_startup_classification() {
        assert_eq!(health_response_for_connection(502, &Value::Null, false), HealthProbe::Invalid);
        assert_eq!(Lifecycle::default().step(0, HealthProbe::Invalid, JobState::Unknown, false), RecoveryAction::Protocol);
        assert_eq!(health_response_for_connection(503, &Value::Null, false), HealthProbe::NoAnswer);
        assert_eq!(health_response_for_connection(200, &Value::Null, true), HealthProbe::Invalid);
        for reason in ["protocol", "oldApp", "oldService", "unverifiedService"] {
            assert_eq!(recovery_status(reason), "incompatible");
        }
    }
    #[test]
    fn protocol_major_only() {
        assert!(check_hello(&json!({"protocol":"2.9.1"})).is_ok());
        assert_eq!(check_hello(&json!({"protocol":"1.5.0"})), Err("oldService"));
        assert!(check_hello(&json!({"protocol":"3.0.0"})).is_ok());
        assert!(check_hello(&json!({"protocol":"3.9.1","future":true})).is_ok());
        assert_eq!(check_hello(&json!({"protocol":"4.0.0"})), Err("oldApp"));
        assert_eq!(check_hello(&json!({"protocol":"oops"})), Err("protocol"));
    }
    #[test]
    fn sse_cr_delimiters_and_split_crlf() {
        let mut s = Sse::default();
        assert!(s.push(b"event: task\r").unwrap().is_empty());
        let event = s.push(b"\ndata: {}\r\r").unwrap();
        assert_eq!(event.len(), 1);
        assert_eq!(event[0].kind, "task");
        assert!(s.push(b"\n").unwrap().is_empty());
    }
    #[test]
    fn fragmented_sse_and_comments() {
        let mut s = Sse::default();
        assert!(s
            .push(b": keepalive\r\nid: 42\r\nevent: alert\r\ndata: {\"title\":\"")
            .unwrap()
            .is_empty());
        assert!(s.push(&[0xc3]).unwrap().is_empty());
        let events = s
            .push(&[0xa9, b'"', b'}', b'\r', b'\n', b'\r', b'\n'])
            .unwrap();
        assert_eq!(
            events,
            vec![Event {
                id: Some(42),
                kind: "alert".into(),
                data: "{\"title\":\"é\"}".into()
            }]
        );
        assert_eq!(
            s.push(b"event: reset\ndata: one\ndata: two\n\n").unwrap()[0].data,
            "one\ntwo"
        );
    }

    #[test]
    fn only_volume_waiting_asks_for_os_approval() {
        let volume = serde_json::json!({"snapshot":{"service":{"waiting":{"kind":"volume","path":"/Volumes/External","since":1}}}});
        let folder = serde_json::json!({"service":{"waiting":{"kind":"folder","path":"/Users/me/Projects/app","since":1}}});
        let other =
            serde_json::json!({"service":{"waiting":{"kind":"network","path":"/x","since":1}}});
        assert_eq!(
            volume_waiting(&volume).as_deref(),
            Some("/Volumes/External")
        );
        assert_eq!(volume_waiting(&folder), None);
        assert_eq!(volume_waiting(&other), None);
        assert_eq!(volume_waiting(&serde_json::json!({"service":{}})), None);
    }
    #[test]
    fn launchd_environment_reads_only_the_job_block() {
        let text = "gui/501/com.pacer.serve = {\n\tinherited environment = {\n\t\tSSH_AUTH_SOCK => /tmp/x\n\t}\n\tdefault environment = {\n\t\tPATH => /usr/bin\n\t}\n\tenvironment = {\n\t\tPACER_HOME => /Users/u/.pacer\n\t\tPACER_PORT => 5000\n\t\tHOME => /Users/u\n\t}\n\tstate = running\n}\n";
        assert_eq!(
            launchd_environment(text),
            vec![
                ("PACER_HOME".to_owned(), "/Users/u/.pacer".to_owned()),
                ("PACER_PORT".to_owned(), "5000".to_owned()),
                ("HOME".to_owned(), "/Users/u".to_owned()),
            ]
        );
        assert!(launchd_environment("state = running\n").is_empty());
    }
    #[test]
    fn systemd_environment_handles_quoted_assignments() {
        let text = "LoadState=loaded\nEnvironment=HOME=/home/u \"PATH=/a b:/usr/bin\" PACER_HOME=/home/u/.pacer\nActiveState=active\n";
        assert_eq!(
            systemd_environment(text),
            vec![
                ("HOME".to_owned(), "/home/u".to_owned()),
                ("PATH".to_owned(), "/a b:/usr/bin".to_owned()),
                ("PACER_HOME".to_owned(), "/home/u/.pacer".to_owned()),
            ]
        );
        assert!(systemd_environment("LoadState=loaded\n").is_empty());
    }
    #[test]
    fn job_owner_defaults_to_the_standard_home_and_port() {
        let env = vec![("HOME".to_owned(), "/Users/u".to_owned())];
        assert_eq!(job_owner(&env, "/Users/u/.pacer"), ("/Users/u/.pacer".to_owned(), 4317));
        let env = vec![
            ("PACER_HOME".to_owned(), "/tmp/other".to_owned()),
            ("PACER_PORT".to_owned(), "5000".to_owned()),
        ];
        assert_eq!(job_owner(&env, "/Users/u/.pacer"), ("/tmp/other".to_owned(), 5000));
        let env = vec![("PACER_PORT".to_owned(), "not-a-port".to_owned())];
        assert_eq!(job_owner(&env, "/Users/u/.pacer").1, 4317);
    }
    #[test]
    fn a_job_is_foreign_when_its_home_or_port_differs() {
        let env = |home: &str, port: Option<&str>| {
            let mut env = vec![("PACER_HOME".to_owned(), home.to_owned())];
            env.extend(port.map(|port| ("PACER_PORT".to_owned(), port.to_owned())));
            env
        };
        let ours = Path::new("/Users/u/.pacer");
        assert_eq!(foreign_owner(&env("/Users/u/.pacer", None), "/Users/u/.pacer", ours, 4317), None);
        assert_eq!(foreign_owner(&[], "/Users/u/.pacer", ours, 4317), None);
        assert_eq!(
            foreign_owner(&env("/Users/u/work", None), "/Users/u/.pacer", ours, 4317),
            Some(JobOwner { home: "/Users/u/work".to_owned(), port: 4317 })
        );
        // Same home, different port: still another pacer.
        assert_eq!(
            foreign_owner(&env("/Users/u/.pacer", Some("5000")), "/Users/u/.pacer", ours, 4317),
            Some(JobOwner { home: "/Users/u/.pacer".to_owned(), port: 5000 })
        );
        assert_eq!(foreign_owner(&env("/Users/u/.pacer", Some("5000")), "/Users/u/.pacer", ours, 5000), None);
    }
    #[test]
    fn a_symlinked_home_is_the_same_pacer() {
        let root = std::env::temp_dir().join(format!("pacer-foreign-{}", std::process::id()));
        let real = root.join("real");
        let link = root.join("link");
        std::fs::create_dir_all(&real).unwrap();
        let _ = std::fs::remove_file(&link);
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let env = vec![("PACER_HOME".to_owned(), link.to_string_lossy().into_owned())];
        assert_eq!(foreign_owner(&env, "/unused", &real, 4317), None);
        // Port-only detection still works through the symlink.
        let owner = JobOwner { home: link.to_string_lossy().into_owned(), port: 5000 };
        assert_eq!(foreign_diagnosis(&owner, &real, 4317, "").port, Some(5000));
        std::fs::remove_dir_all(&root).unwrap();
    }
    #[test]
    fn foreign_page_names_the_port_only_when_the_folder_matches() {
        let ours = Path::new("/Users/u/.pacer");
        let other_port = JobOwner { home: "/Users/u/.pacer".to_owned(), port: 5000 };
        let detail = foreign_diagnosis(&other_port, ours, 4317, "/Users/u");
        assert_eq!(detail.page, "foreign");
        assert_eq!(detail.path.as_deref(), Some("~/.pacer"));
        assert_eq!((detail.port, detail.app_port), (Some(5000), Some(4317)));
        let other_home = JobOwner { home: "/Users/u/work".to_owned(), port: 5000 };
        let detail = foreign_diagnosis(&other_home, ours, 4317, "/Users/u");
        assert_eq!(detail.path.as_deref(), Some("~/work"));
        assert_eq!((detail.port, detail.app_port), (None, None));
    }
    #[test]
    fn unconfirmed_or_foreign_jobs_are_not_managed() {
        assert!(!may_manage_job(JobState::Foreign, true));
        assert!(!may_manage_job(JobState::Foreign, false));
        assert!(!may_manage_job(JobState::Unknown, true));
        assert!(may_manage_job(JobState::Unknown, false));
        for job in [JobState::NotLoaded, JobState::Stopped, JobState::Running] {
            assert!(may_manage_job(job, true));
            assert!(may_manage_job(job, false));
        }
    }
    #[test]
    fn foreign_job_is_never_started_or_restarted() {
        use HealthProbe::*;
        use RecoveryAction::*;
        let mut state = Lifecycle::default();
        assert_eq!(state.step(0, Refused, JobState::Foreign, false), RecoveryAction::Foreign);
        for now in [20, 40, 60, 80, 140, 220] {
            assert_eq!(state.step(now, NoAnswer, JobState::Foreign, false), RecoveryAction::Foreign, "{now}");
            assert_eq!(state.step(now, Refused, JobState::Foreign, false), RecoveryAction::Foreign, "{now}");
        }
        // A healthy service on this shell's own port is still used.
        assert_eq!(state.step(300, Ready, JobState::Foreign, false), Connect);
        // Once the job is ours again, normal recovery resumes.
        assert_eq!(state.step(301, Refused, JobState::Stopped, false), Start);
    }
    #[test]
    fn one_page_per_pass_explains_a_missing_cli() {
        use RecoveryAction::*;
        let none = JobState::NotLoaded;
        for macos in [true, false] {
            assert_eq!(shell_page(false, Install, HealthProbe::Refused, none, false, macos), "install");
            // The Wait passes between gated installs keep the page.
            assert_eq!(shell_page(false, Wait, HealthProbe::Refused, none, false, macos), "install");
            assert_eq!(shell_page(false, Connect, HealthProbe::Ready, JobState::Unknown, false, macos), "install");
            assert_eq!(shell_page(false, Install, HealthProbe::Refused, none, true, macos), "starting");
            assert_eq!(shell_page(false, Connect, HealthProbe::Ready, JobState::Unknown, true, macos), "starting");
            assert_eq!(shell_page(false, Start, HealthProbe::Refused, JobState::Unknown, true, macos), "starting");
            assert_eq!(shell_page(false, Wait, HealthProbe::Refused, JobState::Running, false, macos), "starting");
            assert_eq!(shell_page(false, Start, HealthProbe::Refused, JobState::Stopped, false, macos), "starting");
            assert_eq!(shell_page(false, RecoveryAction::Foreign, HealthProbe::Refused, JobState::Foreign, true, macos), "foreign");
            assert_eq!(shell_page(true, Install, HealthProbe::Refused, none, false, macos), "permission");
            assert_eq!(shell_page(true, RecoveryAction::Foreign, HealthProbe::Refused, JobState::Foreign, false, macos), "permission");
        }
        // macOS never starts an unconfirmed job, so the page stays "starting" until the job is known.
        assert_eq!(shell_page(false, Start, HealthProbe::Refused, JobState::Unknown, false, true), "starting");
        // Linux would start `pacer serve` for an unknown job, which needs a CLI.
        assert_eq!(shell_page(false, Start, HealthProbe::Refused, JobState::Unknown, false, false), "install");
        assert_eq!(shell_page(false, Wait, HealthProbe::Refused, JobState::Unknown, false, false), "install");
        assert_eq!(shell_page(false, Wait, HealthProbe::NoAnswer, JobState::Unknown, false, false), "install");
        // The job isn't queried for other probes; their pages stay (protocol, unreachable).
        assert_eq!(shell_page(false, Protocol, HealthProbe::Invalid, JobState::Unknown, false, false), "starting");
        assert_eq!(shell_page(false, Wait, HealthProbe::Unreachable, JobState::Unknown, false, false), "starting");
    }
    #[test]
    fn linux_without_systemd_or_cli_shows_install_instead_of_stuck() {
        let mut state = Lifecycle::default();
        for now in 0..70 {
            let action = state.step(now, HealthProbe::Refused, JobState::Unknown, false);
            assert_eq!(shell_page(false, action, HealthProbe::Refused, JobState::Unknown, false, false), "install", "{now}");
        }
    }
    #[test]
    fn missing_cli_page_holds_across_gated_install_passes() {
        let mut state = Lifecycle::default();
        for now in 0..70 {
            let action = state.step(now, HealthProbe::Refused, JobState::NotLoaded, false);
            assert_eq!(shell_page(false, action, HealthProbe::Refused, JobState::NotLoaded, false, true), "install", "{now}");
        }
    }
    #[test]
    fn display_home_abbreviates_only_the_home_prefix() {
        assert_eq!(display_home("/Users/u/.pacer", "/Users/u"), "~/.pacer");
        assert_eq!(display_home("/Users/u", "/Users/u"), "~");
        assert_eq!(display_home("/Users/user2/.pacer", "/Users/u"), "/Users/user2/.pacer");
        assert_eq!(display_home("/tmp/x", ""), "/tmp/x");
    }
}

#[cfg(test)]
mod startup_tests {
    use super::*;
    use std::time::{Duration, Instant};
    #[test]
    fn shell_delivery_waits_for_the_deferred_shell_script() {
        let script = shell_delivery("renderShell", r#"{"page":"takeoverRestored"}"#);
        assert!(script.starts_with(SHELL_DELIVER.trim_end()));
        assert!(script.ends_with(r#"("renderShell", {"page":"takeoverRestored"});"#));
    }
    #[test]
    fn stuck_threshold_survives_retries_and_resets_only_when_ready() {
        let now = Instant::now();
        let mut startup = Startup {
            since: Some(now),
            error: String::new(),
        };
        startup.failed(
            now + Duration::from_secs(30),
            "Session exchange failed (HTTP 401)",
        );
        assert!(!startup.stuck(now + Duration::from_secs(44)));
        let detail = startup.diagnosis(now + Duration::from_secs(45)).unwrap();
        assert_eq!(detail.page, "stuck");
        assert_eq!(
            detail.error.as_deref(),
            Some("Session exchange failed (HTTP 401)")
        );
        assert!(startup.stuck(now + Duration::from_secs(3600)));
        startup.ready();
        assert!(!startup.stuck(now + Duration::from_secs(3600)));
        startup.failed(now + Duration::from_secs(3600), "Session expired");
        assert!(!startup.stuck(now + Duration::from_secs(3644)));
        assert!(startup.stuck(now + Duration::from_secs(3645)));
    }
}

#[cfg(test)]
mod fixture_tray_tests {
    use super::*;
    #[test]
    fn isolated_tray_authenticates_its_own_store_through_only_the_exact_service() {
        let origin = "http://127.0.0.1:54321";
        for path in ["/app/auth?code=separate-once", "/app/", "/app/tray.html"] {
            assert!(fixture_tray_navigation(
                &Url::parse(&format!("{origin}{path}")).unwrap(),
                origin
            ));
        }
        for url in [
            "http://127.0.0.1:54322/app/tray.html",
            "https://example.com/app/auth?code=once",
            "http://127.0.0.1:54321/v3/snapshot",
            "http://127.0.0.1:54321/app/other.html",
            "tauri://localhost/index.html",
        ] {
            assert!(!fixture_tray_navigation(&Url::parse(url).unwrap(), origin));
        }
        let auth = Url::parse(&format!("{origin}/app/auth?code=separate-once")).unwrap();
        assert!(fixture_tray_auth(&auth, origin));
        assert!(!fixture_tray_auth(&auth, "http://127.0.0.1:54322"));
        assert!(!fixture_tray_auth(
            &Url::parse(&format!("{origin}/app/tray.html")).unwrap(),
            origin
        ));
        assert!(!fixture_tray_auth(
            &Url::parse(&format!("{origin}/app/auth")).unwrap(),
            origin
        ));
    }
}

// Fixture webviews deliberately have distinct nonpersistent stores. The tray
// needs its own one-use sign-in and a same-origin hop before loading its page.
#[cfg(any(test, feature = "ota-fixture"))]
pub fn fixture_tray_auth(url: &Url, origin: &str) -> bool {
    local_origin(url).as_deref() == Some(origin)
        && url.path() == "/app/auth"
        && url
            .query_pairs()
            .any(|(key, value)| key == "code" && !value.is_empty())
}
#[cfg(any(test, feature = "ota-fixture"))]
pub fn fixture_tray_navigation(url: &Url, origin: &str) -> bool {
    local_origin(url).as_deref() == Some(origin)
        && matches!(url.path(), "/app/auth" | "/app/" | "/app/tray.html")
}

/// Public connection diagnostics never confer native update authority or expose paths.
pub fn desktop_update_connection(
    configured: bool,
    alive: bool,
    error: Option<pacer_desktop::ota::OtaError>,
    takeover: bool,
    supports_takeover: bool,
) -> serde_json::Value {
    let (state, reason) = if !configured {
        ("unsupported", None)
    } else if alive {
        ("available", None)
    } else if let Some(error) = error {
        ("unavailable", Some(if error == pacer_desktop::ota::OtaError::Identity {
            if takeover && supports_takeover { "service-takeover" } else { "service-identity" }
        } else if error == pacer_desktop::ota::OtaError::HandshakeClosed {
            "handshake"
        } else {
            "connection"
        }))
    } else {
        ("connecting", None)
    };
    let mut result = serde_json::json!({ "state": state, "reason": reason });
    if reason == Some("connection") {
        if let Some(kind) = error.and_then(connection_error_kind) {
            result["error"] = serde_json::json!(kind);
        }
    }
    result
}

/// Stable kebab-case kind for the generic "connection" reason; never carries paths or messages.
pub fn connection_error_kind(error: pacer_desktop::ota::OtaError) -> Option<&'static str> {
    use pacer_desktop::ota::OtaError;
    match error {
        OtaError::Unavailable => Some("unavailable"),
        OtaError::Invalid => Some("invalid"),
        OtaError::Io => Some("io"),
        OtaError::Busy => Some("busy"),
        OtaError::Timeout => Some("timeout"),
        OtaError::Interrupted => Some("interrupted"),
        OtaError::RecoveryFailed => Some("recovery-failed"),
        OtaError::Identity | OtaError::HandshakeClosed => None,
    }
}

#[cfg(test)]
mod desktop_connection_tests {
    use super::*;
    use pacer_desktop::ota::OtaError;
    #[test]
    fn each_offer_pass_replaces_the_work_counts_and_version() {
        let mut inspection = serde_json::json!({"label":"com.pacer.serve","currentVersion":"0.2.3","work":{"tasks":4,"terminals":1}});
        refresh_takeover_work(&mut inspection, Some("0.2.4"), Some(0), None);
        assert_eq!(inspection, serde_json::json!({"label":"com.pacer.serve","currentVersion":"0.2.4","work":{"tasks":0,"terminals":null}}));
    }
    #[test]
    fn relink_failure_notification_is_plain_and_names_a_next_step() {
        let (title, body) = TAKEOVER_RELINK_FAILED;
        assert_eq!(title, "Terminal command not changed");
        assert!(body.starts_with("The app's service is running, but the terminal command still runs another build."));
        assert!(body.contains("reopen pacer"));
        assert!(!body.contains('{') && !body.contains(':'));
    }
    #[test]
    fn connection_failure_is_not_an_up_to_date_or_manual_only_state() {
        assert_eq!(desktop_update_connection(true, false, Some(OtaError::Identity), false, true), serde_json::json!({"state":"unavailable","reason":"service-identity"}));
        assert_eq!(desktop_update_connection(true, false, Some(OtaError::Io), true, true), serde_json::json!({"state":"unavailable","reason":"connection","error":"io"}));
        assert_eq!(desktop_update_connection(true, false, Some(OtaError::HandshakeClosed), false, true), serde_json::json!({"state":"unavailable","reason":"handshake"}));
        assert_eq!(desktop_update_connection(true, false, Some(OtaError::Identity), true, true)["reason"], "service-takeover");
        assert_eq!(desktop_update_connection(true, false, Some(OtaError::Identity), true, false)["reason"], "service-identity");
    }
    #[test]
    fn connection_reason_names_every_error_kind_and_only_then() {
        for (error, kind) in [
            (OtaError::Unavailable, "unavailable"),
            (OtaError::Invalid, "invalid"),
            (OtaError::Io, "io"),
            (OtaError::Busy, "busy"),
            (OtaError::Timeout, "timeout"),
            (OtaError::Interrupted, "interrupted"),
            (OtaError::RecoveryFailed, "recovery-failed"),
        ] {
            assert_eq!(
                desktop_update_connection(true, false, Some(error), false, true),
                serde_json::json!({"state":"unavailable","reason":"connection","error":kind})
            );
        }
        for (error, takeover) in [(OtaError::Identity, true), (OtaError::Identity, false), (OtaError::HandshakeClosed, false)] {
            assert!(desktop_update_connection(true, false, Some(error), takeover, true).get("error").is_none());
        }
        assert!(desktop_update_connection(true, true, Some(OtaError::Io), false, true).get("error").is_none());
        assert!(desktop_update_connection(true, false, None, false, true).get("error").is_none());
        assert!(desktop_update_connection(false, false, Some(OtaError::Io), false, true).get("error").is_none());
    }
    #[test]
    fn live_authority_and_build_support_are_distinct_from_pending_connection() {
        assert_eq!(desktop_update_connection(false, false, None, true, true)["state"], "unsupported");
        assert_eq!(desktop_update_connection(true, false, None, true, true)["state"], "connecting");
        assert_eq!(desktop_update_connection(true, true, Some(OtaError::Identity), true, true), serde_json::json!({"state":"available","reason":null}));
    }
    #[test]
    fn takeover_precedes_version_gate_unless_dismissed() {
        assert_eq!(launch_gate(true, false), LaunchGate::Takeover);
        assert_eq!(launch_gate(true, true), LaunchGate::Version);
        assert_eq!(launch_gate(false, false), LaunchGate::Version);
    }
    #[test]
    fn a_kept_consent_is_never_offered_at_launch_but_a_replaced_one_is() {
        // keep:false keeps the launch page, unless this exact build was dismissed.
        assert!(launch_offer(false, false));
        assert!(!launch_offer(false, true));
        // keep:true is offered only through Settings → Updates, never at launch.
        assert!(!launch_offer(true, false));
        assert!(!launch_offer(true, true));
    }
    #[test]
    fn a_takeover_reason_is_read_as_its_step_and_the_check_that_failed() {
        assert_eq!(
            takeover_failure_step("stop-original:identity:job-still-loaded"),
            ("stop-original", "job-still-loaded")
        );
        assert_eq!(
            takeover_failure_step("stop-original:identity"),
            ("stop-original", "identity")
        );
        assert_eq!(takeover_failure_step("redetect:identity"), ("redetect", "identity"));
        // A code that names no step reports only safe public names.
        assert_eq!(takeover_failure_step(""), ("unknown", "unknown"));
        assert_eq!(takeover_failure_step("/tmp/pacer"), ("unknown", "unknown"));
        // A predicate that is not a plain word falls back to the public error name.
        assert_eq!(
            takeover_failure_step("stop-original:identity:PID 4317"),
            ("stop-original", "identity")
        );
    }
    #[test]
    fn an_unfinished_takeover_blocks_service_actions_and_outcomes_are_held() {
        use pacer_desktop::ota::takeover::journal::TakeoverState::*;
        // Pending wins over any older outcome: the helper or recovery job owns the service.
        for latest in [None, Some((Committed, false)), Some((Restored, true)), Some((RecoveryFailed, false))] {
            assert_eq!(takeover_gate(Some(UnfinishedTakeoverNext::Wait), latest), Some("takeoverProgress"));
        }
        assert_eq!(takeover_gate(None, Some((RecoveryFailed, true))), Some("takeoverFailed"));
        assert_eq!(takeover_gate(None, Some((Restored, false))), Some("takeoverRestored"));
        // A restored outcome is shown once; a commit needs no page.
        assert_eq!(takeover_gate(None, Some((Restored, true))), None);
        assert_eq!(takeover_gate(None, Some((Committed, false))), None);
        assert_eq!(takeover_gate(None, None), None);
    }
    #[test]
    fn a_stuck_takeover_journal_is_recovered_once_then_reported() {
        use pacer_desktop::ota::takeover::journal::{TakeoverOrigin, UnfinishedTakeover};
        use std::collections::HashSet;
        let tx = |id: &str, readable: bool| UnfinishedTakeover {
            transaction_id: id.into(),
            readable,
            origin: readable.then(|| TakeoverOrigin { bundled_cli: format!("/app-{id}/pacer").into(), boot_id: "boot".into() }),
        };
        let ours = |_: &TakeoverOrigin| true;
        let none = HashSet::new();
        assert_eq!(unfinished_takeover_next(&[], |_| false, &none, ours), None);
        // A loaded recovery job owns the transaction.
        assert_eq!(unfinished_takeover_next(&[tx("tx-1", true)], |_| true, &none, ours), Some(UnfinishedTakeoverNext::Wait));
        // The helper was killed before it armed recovery: run recovery once.
        assert_eq!(unfinished_takeover_next(&[tx("tx-1", true)], |_| false, &none, ours), Some(UnfinishedTakeoverNext::Recover("tx-1".into())));
        let attempted: HashSet<String> = ["tx-1".to_string()].into();
        assert_eq!(unfinished_takeover_next(&[tx("tx-1", true)], |_| false, &attempted, ours), Some(UnfinishedTakeoverNext::Failed(StuckTakeover::Unrecovered)));
        assert_eq!(unfinished_takeover_next(&[tx("tx-1", true), tx("tx-2", true)], |id| id == "tx-1", &none, ours), Some(UnfinishedTakeoverNext::Recover("tx-2".into())));
        // A transaction another app copy or an earlier boot started is never recovered by this desktop.
        let foreign = |origin: &TakeoverOrigin| origin.bundled_cli != std::path::Path::new("/app-tx-2/pacer");
        assert_eq!(unfinished_takeover_next(&[tx("tx-1", true), tx("tx-2", true)], |id| id == "tx-1", &none, foreign), Some(UnfinishedTakeoverNext::Failed(StuckTakeover::NotThisApp)));
        // Its own recovery job may still finish it.
        assert_eq!(unfinished_takeover_next(&[tx("tx-2", true)], |_| true, &none, foreign), Some(UnfinishedTakeoverNext::Wait));
        // A damaged journal cannot be recovered or waited on.
        assert_eq!(unfinished_takeover_next(&[tx("tx-1", true), tx("tx-2", false)], |_| true, &none, ours), Some(UnfinishedTakeoverNext::Failed(StuckTakeover::Unreadable)));
        // Recovery in flight shows progress; a stuck journal shows the recovery-failed page.
        use pacer_desktop::ota::takeover::journal::TakeoverState::*;
        assert_eq!(takeover_gate(Some(UnfinishedTakeoverNext::Recover("tx-1".into())), None), Some("takeoverProgress"));
        for stuck in [StuckTakeover::Unrecovered, StuckTakeover::Unreadable, StuckTakeover::NotThisApp] {
            assert_eq!(takeover_gate(Some(UnfinishedTakeoverNext::Failed(stuck)), Some((Restored, false))), Some("takeoverFailed"));
        }
        assert_eq!(takeover_failure_reason(&UnfinishedTakeoverNext::Failed(StuckTakeover::Unreadable)), Some("journal:unreadable"));
        assert_eq!(takeover_failure_reason(&UnfinishedTakeoverNext::Failed(StuckTakeover::NotThisApp)), Some("journal:foreign"));
        assert_eq!(takeover_failure_reason(&UnfinishedTakeoverNext::Failed(StuckTakeover::Unrecovered)), None);
    }
    #[test]
    fn only_this_app_bundle_in_this_boot_recovers_a_stuck_takeover() {
        use pacer_desktop::ota::takeover::journal::TakeoverOrigin;
        let temp = tempfile::tempdir().unwrap();
        let cli = temp.path().join("pacer.app/Contents/Resources/pacer");
        std::fs::create_dir_all(cli.parent().unwrap()).unwrap();
        std::fs::write(&cli, b"cli").unwrap();
        let other = temp.path().join("other.app/Contents/Resources/pacer");
        std::fs::create_dir_all(other.parent().unwrap()).unwrap();
        std::fs::write(&other, b"cli").unwrap();
        let recorded = TakeoverOrigin { bundled_cli: cli.clone(), boot_id: "boot-a".into() };
        assert!(started_by_this_app(&recorded, Some(&cli), Some("boot-a")));
        // The same file through a non-canonical path is the same app.
        let dotted = temp.path().join("pacer.app/Contents/../Contents/Resources/pacer");
        assert!(started_by_this_app(&TakeoverOrigin { bundled_cli: dotted, ..recorded.clone() }, Some(&cli), Some("boot-a")));
        // Another app copy, an earlier boot, or an unknown app or boot is not this app.
        assert!(!started_by_this_app(&recorded, Some(&other), Some("boot-a")));
        assert!(!started_by_this_app(&recorded, Some(&cli), Some("boot-b")));
        assert!(!started_by_this_app(&recorded, None, Some("boot-a")));
        assert!(!started_by_this_app(&recorded, Some(&cli), None));
        assert!(!started_by_this_app(&TakeoverOrigin { bundled_cli: temp.path().join("gone/pacer"), ..recorded.clone() }, Some(&cli), Some("boot-a")));
    }
    #[test]
    fn an_unanswerable_recovery_job_query_never_lets_pruning_remove_its_helper() {
        let failed: Option<Result<bool, ()>> = Some(Err(()));
        // Recovery treats an unknown job as absent; the transaction lock serializes a running one.
        assert!(!recovery_job_loaded_for_recovery(failed));
        assert!(!recovery_job_loaded_for_recovery::<()>(None));
        // Pruning treats it as loaded, so a job's program is never deleted.
        assert!(recovery_job_loaded_for_pruning(failed));
        assert!(recovery_job_loaded_for_pruning::<()>(None));
        for answer in [true, false] {
            assert_eq!(recovery_job_loaded_for_recovery(Some(Ok::<_, ()>(answer))), answer);
            assert_eq!(recovery_job_loaded_for_pruning(Some(Ok::<_, ()>(answer))), answer);
        }
    }
    #[test]
    fn a_failed_helper_shows_its_transaction_page_at_once() {
        use pacer_desktop::ota::takeover::journal::TakeoverState::*;
        // A helper that exits after the switch leaves a pending transaction: the
        // in-progress page replaces the offer now, not after the offer's slow hold.
        let next = takeover_failure_next(takeover_gate(Some(UnfinishedTakeoverNext::Wait), None));
        assert_eq!(next, TakeoverFailureNext::Show("takeoverProgress"));
        assert!(!waiting_for_choice(Some("takeoverProgress")));
        assert_eq!(takeover_failure_next(takeover_gate(None, Some((Restored, false)))), TakeoverFailureNext::Show("takeoverRestored"));
        assert_eq!(takeover_failure_next(takeover_gate(None, Some((RecoveryFailed, false)))), TakeoverFailureNext::Show("takeoverFailed"));
        // No transaction started, so nothing changed: offer the choice again.
        assert_eq!(takeover_failure_next(takeover_gate(None, None)), TakeoverFailureNext::Reoffer);
    }
    #[test]
    fn the_takeover_offer_waits_like_the_version_pages() {
        for page in ["takeover", "takeoverRestored", "takeoverFailed", "outdatedService", "unverifiedService"] {
            assert!(waiting_for_choice(Some(page)), "{page}");
            assert_eq!(connection_retry_delay(std::time::Duration::from_secs(1), waiting_for_choice(Some(page))), std::time::Duration::from_secs(30));
        }
        for page in [None, Some("starting"), Some("takeoverProgress"), Some("stuck")] {
            assert!(!waiting_for_choice(page), "{page:?}");
        }
    }
    #[test]
    fn restored_outcome_acknowledgement_is_per_transaction() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!takeover_acknowledged(dir.path(), "tx-one"));
        acknowledge_takeover(dir.path(), "tx-one").unwrap();
        assert!(takeover_acknowledged(dir.path(), "tx-one"));
        assert!(!takeover_acknowledged(dir.path(), "tx-two"));
    }
    #[test]
    fn dismissal_is_strict_and_bound_to_both_hashes() {
        let dir = tempfile::tempdir().unwrap();
        let mut identity = pacer_desktop::ota::bootstrap_identity::LegacyExecutable { device: "1".into(), inode: "2".into(), size: 3, modified_ns: "4".into(), changed_ns: "5".into(), sha256: "a".repeat(64), cdhash: "b".repeat(40) };
        assert!(!takeover_dismissed(dir.path(), &identity));
        dismiss_takeover(dir.path(), &identity).unwrap();
        assert!(takeover_dismissed(dir.path(), &identity));
        identity.cdhash = "c".repeat(40);
        assert!(!takeover_dismissed(dir.path(), &identity));
        identity.cdhash = "b".repeat(40);
        identity.sha256 = "c".repeat(64);
        assert!(!takeover_dismissed(dir.path(), &identity));
        std::fs::write(dir.path().join("takeover-dismissed.json"), format!(r#"{{"schema":1,"sha256":"{}","cdhash":"{}","extra":1}}"#, identity.sha256, identity.cdhash)).unwrap();
        assert!(!takeover_dismissed(dir.path(), &identity));
        // A symlink at the record's name is never followed, even to a valid record.
        let elsewhere = tempfile::tempdir().unwrap();
        dismiss_takeover(elsewhere.path(), &identity).unwrap();
        std::fs::remove_file(dir.path().join("takeover-dismissed.json")).unwrap();
        std::os::unix::fs::symlink(elsewhere.path().join("takeover-dismissed.json"), dir.path().join("takeover-dismissed.json")).unwrap();
        assert!(!takeover_dismissed(dir.path(), &identity));
        // Nor is a directory or another non-regular file.
        std::fs::remove_file(dir.path().join("takeover-dismissed.json")).unwrap();
        std::fs::create_dir(dir.path().join("takeover-dismissed.json")).unwrap();
        assert!(!takeover_dismissed(dir.path(), &identity));
    }
}

#[cfg(test)]
mod bundled_navigation_tests {
    use super::*;
    #[test]
    fn bundle_navigation_is_three_way_and_document_locked() {
        let main=Url::parse("tauri://localhost/").unwrap();
        let tray=Url::parse("tauri://localhost/tray.html?compact=1").unwrap();
        for (current,is_tray) in [(&main,false),(&tray,true)] {
            assert_eq!(bundled_navigation(current,None,is_tray),Navigation::Allow);
            let mut hash=current.clone();hash.set_fragment(Some("/tasks"));
            assert_eq!(bundled_navigation(&hash,Some(current),is_tray),Navigation::Allow);
            for raw in ["file:///tmp/test.app","smb://host/share","custom://launch","http://127.0.0.1:1234/","https://localhost/","https://127.0.0.1/","https://[::1]/","https://localhost./","https://[::ffff:127.0.0.1]/","tauri://localhost/other","tauri://user@localhost/","tauri://localhost/?reload=1"] {
                assert_eq!(bundled_navigation(&Url::parse(raw).unwrap(),Some(current),is_tray),Navigation::Block,"{raw}");
            }
            assert_eq!(bundled_navigation(&Url::parse("https://example.com/docs").unwrap(),Some(current),is_tray),Navigation::OpenExternal);
        }
        assert_eq!(bundled_navigation(&main,Some(&tray),true),Navigation::Block);
        assert_eq!(bundled_navigation(&tray,Some(&main),false),Navigation::Block);
    }
    #[test]
    fn shell_actions_require_the_offering_overlay() {
        let mut page=MainPage::default();page.finished(Url::parse("tauri://localhost/").unwrap());
        for (state,action) in [("welcome",ShellAction::Begin),("consent",ShellAction::Consent{path:true}),("existing",ShellAction::UseApp),("existing",ShellAction::KeepMine),("relink",ShellAction::Relink),("incomplete",ShellAction::Download),("outdatedService",ShellAction::ContinueOldService)] {
            // "install" (the missing command-line tool) offers the download too: it is a failure page.
            for other in ["connected","welcome","consent","existing","takeoverProgress","permission","starting"] {
                page.shell_state(other);
                assert_eq!(page.allows_shell_action(action),other==state,"{other}: {action:?}");
            }
            page.shell_state(state);assert!(page.allows_shell_action(action));
        }
    }

}

/// The script that reopens the bundle once `$1` (the old process) has exited. Every variable
/// value reaches `open` as a positional parameter through `"$@"`, never as shell text.
pub const RELAUNCH_SCRIPT: &str =
    "sleep 1; while kill -0 \"$1\" 2>/dev/null; do sleep 1; done; shift; exec /usr/bin/open -n -g \"$@\"";

/// The variables a relaunch passes to `open --env`: LaunchServices starts the new process from
/// launchd's environment, so without them an app run on a custom pacer home or port would come
/// back on the default ones. A fixture also keeps its sandbox `HOME`, `PATH` and `TMPDIR`, and
/// the `PACER_BIN` the live harness sets in place of the release's Rust front door.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn relaunch_env_names(fixture: bool) -> &'static [&'static str] {
    if fixture {
        &["HOME", "PACER_HOME", "PACER_PORT", "PATH", "TMPDIR", "PACER_BIN"]
    } else {
        &["PACER_HOME", "PACER_PORT"]
    }
}

/// The arguments after `/bin/sh` for a relaunch. Variables that are not set add nothing.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn relaunch_argv(
    pid: u32,
    bundle: &Path,
    route: &str,
    hidden: bool,
    names: &[&str],
    get: impl Fn(&str) -> Option<std::ffi::OsString>,
) -> Vec<std::ffi::OsString> {
    use std::ffi::OsString;
    let mut argv: Vec<OsString> = vec!["-c".into(), RELAUNCH_SCRIPT.into(), "pacer-relaunch".into(), pid.to_string().into()];
    for name in names {
        if let Some(value) = get(name) {
            let mut pair = OsString::from(format!("{name}="));
            pair.push(value);
            argv.push("--env".into());
            argv.push(pair);
        }
    }
    argv.push(bundle.as_os_str().to_owned());
    argv.push("--args".into());
    argv.push(format!("--pacer-relaunch-route={route}").into());
    if hidden {
        argv.push("--pacer-relaunch-hidden".into());
    }
    argv
}

#[cfg(test)]
mod relaunch_tests {
    use super::*;
    use std::ffi::OsString;

    fn argv(vars: &[(&str, &str)], fixture: bool) -> Vec<String> {
        let vars: Vec<(String, String)> = vars.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        relaunch_argv(42, Path::new("/Applications/pacer.app"), "#/tasks", true, relaunch_env_names(fixture), |name| {
            vars.iter().find(|(k, _)| k == name).map(|(_, v)| OsString::from(v))
        })
        .into_iter()
        .map(|a| a.into_string().unwrap())
        .collect()
    }

    #[test]
    fn without_a_custom_home_or_port_the_command_is_unchanged() {
        assert_eq!(
            argv(&[("HOME", "/Users/u"), ("PATH", "/usr/bin"), ("TMPDIR", "/tmp/x")], false),
            ["-c", RELAUNCH_SCRIPT, "pacer-relaunch", "42", "/Applications/pacer.app", "--args", "--pacer-relaunch-route=#/tasks", "--pacer-relaunch-hidden"]
        );
    }

    #[test]
    fn a_custom_home_or_port_is_passed_on() {
        assert_eq!(
            argv(&[("PACER_HOME", "/srv/pacer")], false)[4..7],
            ["--env", "PACER_HOME=/srv/pacer", "/Applications/pacer.app"]
        );
        assert_eq!(
            argv(&[("PACER_HOME", "/srv/pacer"), ("PACER_PORT", "7433")], false)[4..9],
            ["--env", "PACER_HOME=/srv/pacer", "--env", "PACER_PORT=7433", "/Applications/pacer.app"]
        );
    }

    #[test]
    fn values_with_spaces_equals_or_shell_syntax_stay_one_argument() {
        let home = "/Users/u/my pacer=home; $(touch /tmp/x) \"q\"";
        let built = argv(&[("PACER_HOME", home)], false);
        assert_eq!(built[5], format!("PACER_HOME={home}"));
        // The script is fixed text; values only ever arrive as positional parameters.
        assert_eq!(built[1], RELAUNCH_SCRIPT);
        assert!(!RELAUNCH_SCRIPT.contains("PACER"));
    }

    #[test]
    fn a_fixture_also_keeps_its_sandbox_home_path_and_temp_folder() {
        let built = argv(&[("HOME", "/s/home"), ("PACER_HOME", "/s/home"), ("PACER_PORT", "5000"), ("PATH", "/usr/bin"), ("TMPDIR", "/s/tmp"), ("PACER_BIN", "/s/p")], true);
        assert_eq!(
            built[4..16],
            ["--env", "HOME=/s/home", "--env", "PACER_HOME=/s/home", "--env", "PACER_PORT=5000", "--env", "PATH=/usr/bin", "--env", "TMPDIR=/s/tmp", "--env", "PACER_BIN=/s/p"]
        );
        // A release build never passes PACER_BIN, HOME, PATH or TMPDIR on.
        assert!(!argv(&[("PACER_BIN", "/s/p"), ("HOME", "/s/home")], false).iter().any(|a| a.contains("PACER_BIN") || a.contains("HOME=")));
    }
}

#[cfg(test)]
mod unusable_service_tests {
    use super::*;
    const READY: HealthProbe = HealthProbe::Ready;
    const RUNNING: JobState = JobState::Running;

    /// Sign-in fails at every Connect from `start`; returns the action at each second up to `end`.
    fn run(owner: bool, start: u64, end: u64) -> Vec<(u64, RecoveryAction)> {
        let mut lifecycle = Lifecycle { owner, ..Default::default() };
        let mut seen = Vec::new();
        for now in start..=end {
            let action = lifecycle.step(now, READY, RUNNING, false);
            if action == RecoveryAction::Connect {
                lifecycle.connect_failed(now);
            }
            seen.push((now, action));
        }
        seen
    }

    #[test]
    fn a_service_that_answers_but_refuses_sign_in_is_reinstalled_after_30_seconds() {
        let seen = run(true, 100, 129);
        assert!(seen.iter().all(|(_, a)| *a != RecoveryAction::Restart), "29 s: still waiting");
        let seen = run(true, 100, 130);
        assert_eq!(seen.last().unwrap(), &(130, RecoveryAction::Restart));
    }

    #[test]
    fn failed_sign_ins_back_off_instead_of_spinning() {
        let connects: Vec<u64> = run(true, 0, 29)
            .into_iter()
            .filter(|(_, a)| *a == RecoveryAction::Connect)
            .map(|(t, _)| t)
            .collect();
        assert_eq!(connects, [0, 2, 6, 14]);
        let connects = run(false, 0, 120).into_iter().filter(|(_, a)| *a == RecoveryAction::Connect).count();
        assert!(connects <= 9, "{connects} sign-ins in two minutes");
    }

    #[test]
    fn an_app_that_does_not_own_the_installation_never_reinstalls() {
        assert!(run(false, 0, 600).iter().all(|(_, a)| *a != RecoveryAction::Restart));
    }

    #[test]
    fn a_successful_session_resets_the_clock() {
        let mut lifecycle = Lifecycle { owner: true, ..Default::default() };
        assert_eq!(lifecycle.step(0, READY, RUNNING, false), RecoveryAction::Connect);
        lifecycle.connect_failed(0);
        // Connected later; the session ended and the shell calls ready().
        lifecycle.ready();
        assert!(!lifecycle.connect_backoff());
        assert_eq!(lifecycle.step(29, READY, RUNNING, false), RecoveryAction::Connect);
        lifecycle.connect_failed(29);
        assert_ne!(lifecycle.step(40, READY, RUNNING, false), RecoveryAction::Restart, "only 11 s since the reset");
    }

    #[test]
    fn a_hold_or_a_silent_service_clears_the_sign_in_failures() {
        let mut lifecycle = Lifecycle { owner: true, ..Default::default() };
        lifecycle.step(0, READY, RUNNING, false);
        lifecycle.connect_failed(0);
        // Waiting on a permission or consent window: no service action, and the clock restarts.
        assert_eq!(lifecycle.step(40, READY, RUNNING, true), RecoveryAction::Connect);
        assert!(!lifecycle.connect_backoff());
        assert_eq!(lifecycle.step(41, READY, RUNNING, false), RecoveryAction::Connect);
        // A service that stops answering is handled by the silent-service rules instead.
        lifecycle.connect_failed(41);
        lifecycle.step(42, HealthProbe::Refused, RUNNING, false);
        assert!(!lifecycle.connect_backoff());
    }

    /// Runs a service that answers but refuses every sign-in from `start` to `end` and
    /// returns the times of the reinstalls. `session_at` signs in once at that time.
    fn reinstalls(lifecycle: &mut Lifecycle, start: u64, end: u64, session_at: Option<u64>) -> Vec<u64> {
        let mut at = Vec::new();
        for now in start..=end {
            if session_at == Some(now) {
                lifecycle.signed_in();
                lifecycle.ready();
            }
            match lifecycle.step(now, READY, RUNNING, false) {
                RecoveryAction::Connect => lifecycle.connect_failed(now),
                RecoveryAction::Restart => {
                    at.push(now);
                    // The install succeeded; the shell starts the clocks over.
                    lifecycle.ready();
                }
                _ => {}
            }
        }
        at
    }

    #[test]
    fn a_service_that_keeps_refusing_sign_in_is_reinstalled_with_backoff() {
        let mut lifecycle = Lifecycle { owner: true, ..Default::default() };
        let at = reinstalls(&mut lifecycle, 0, 6000, None);
        assert_eq!(at[0], 30);
        let gaps: Vec<u64> = at.windows(2).map(|w| w[1] - w[0]).collect();
        assert!(gaps.len() >= 3, "{at:?}");
        assert!(gaps[0] >= 300 && gaps[0] < 340, "{gaps:?}");
        assert!(gaps[1] >= 900 && gaps[1] < 940, "{gaps:?}");
        assert!(gaps[2..].iter().all(|gap| *gap >= 1800 && *gap < 1840), "capped at 30 min: {gaps:?}");
        assert!(lifecycle.reinstall_wait(at[at.len() - 1] + 1).is_some());
    }

    #[test]
    fn a_session_resets_the_reinstall_backoff_and_try_again_skips_it() {
        let mut lifecycle = Lifecycle { owner: true, ..Default::default() };
        assert_eq!(reinstalls(&mut lifecycle, 0, 100, None), [30]);
        // Signed in at 100: the next refusal reinstalls after the usual 30 s, not 5 minutes.
        assert_eq!(reinstalls(&mut lifecycle, 100, 200, Some(100)), [130]);
        assert!(lifecycle.reinstall_wait(131).is_some());
        // Try again: act at once, without the backoff.
        lifecycle.retry();
        assert_eq!(lifecycle.reinstall_wait(140), None);
        assert_eq!(lifecycle.step(140, READY, RUNNING, false), RecoveryAction::Connect);
        lifecycle.connect_failed(140);
        let at = reinstalls(&mut lifecycle, 141, 300, None);
        assert_eq!(at.first().copied(), Some(170), "{at:?}");
    }

    #[test]
    fn after_a_failed_reinstall_the_owner_backoff_applies() {

        // Reproduce in one instance: 30 s of refused sign-in, a failed install, then 20 s.
        let mut l = Lifecycle { owner: true, ..Default::default() };
        let mut now = 0;
        loop {
            match l.step(now, READY, RUNNING, false) {
                RecoveryAction::Connect => l.connect_failed(now),
                RecoveryAction::Restart => break,
                _ => {}
            }
            now += 1;
        }
        assert_eq!(now, 30);
        l.failed(now);
        // Sign-in keeps failing; the next reinstall waits for the 30 s window and the 20 s retry.
        let mut next = now + 1;
        loop {
            match l.step(next, READY, RUNNING, false) {
                RecoveryAction::Connect => l.connect_failed(next),
                RecoveryAction::Restart => break,
                _ => {}
            }
            next += 1;
        }
        assert!(next >= now + UNUSABLE_SECS, "reinstalled again after {} s", next - now);
    }
}
