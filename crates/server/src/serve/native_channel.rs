//! The native desktop channel when the TypeScript core is off (S4.12, S4.11): the Rust service
//! answers the desktop's and the helper's control socket itself, with `pacer-desktop-native`,
//! and runs the desktop update state machine (`pacer-desktop-update`) behind it.
//!
//! Release builds pin each role's code requirement to the compiled Developer ID Team through
//! [`TrustCode`], and open the channel only when [`NATIVE_DESKTOP_UPDATES_IN_RELEASE`] says so.
//! The acceptance harness opens it under `PACER_TEST_SEAM_NATIVE_ROOT` (test-seams builds only),
//! with executable pins standing in for code signatures; production's `verifyService` and its
//! signing checks are never reached from a test.
use super::native_trust::{NativeRole, NativeTrust};
use pacer_desktop_native::ProcessIdentity;
use pacer_desktop_native::channel::{Channel, ChannelHandle, Config};
use pacer_desktop_native::peer::{CodeIdentity, ProcessDetails, Role};
use pacer_desktop_update::authority::{self, Authority};
use pacer_desktop_update::deps::{Admission, HomeSettings, Outbox, SystemClock, random_unit};
use pacer_desktop_update::helper::NativeAdapter;
use pacer_desktop_update::installation::{self, Context};
use pacer_desktop_update::{Deps, Runtime, native_tx, ops};
use pacer_foundation::Ctx;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// Whether a release build serves desktops and runs native desktop updates with the core off.
///
/// MAINTAINER DECISION (S4.11). TypeScript opens its channel whenever signing pins are compiled.
/// Release builds keep the channel closed, exactly as before S4.11: the desktop then sees no
/// core-off update service. Flip this only when ALL of these preconditions hold:
/// 1. process coverage of an install (`assertNativeProcessCoverage`) is ported, and
///    `production_verify_service` no longer refuses every `coverage` check;
/// 2. launchd's view of the service is checked (`launchctl print` pid matches this process);
/// 3. every running desktop and helper process of the bundle is verified (`verifyProcess`);
/// 4. the authority has its negative tests (`authorize_install`, `verify_outcome`, helper
///    requests, `desktop_ready`: S4.11 review N2);
/// 5. a live run with a Developer ID-signed fixture bundle has passed.
pub const NATIVE_DESKTOP_UPDATES_IN_RELEASE: bool = false;

/// Code requirements from the compiled signing pins.
pub struct TrustCode(pub NativeTrust);

fn native_role(role: Role) -> NativeRole {
    match role {
        Role::Desktop => NativeRole::Desktop,
        Role::Cli => NativeRole::Cli,
        Role::Helper => NativeRole::Helper,
    }
}

impl CodeIdentity for TrustCode {
    fn check_static(&self, path: &Path, role: Role) -> bool {
        self.0.verify_static(path, native_role(role)).is_ok()
    }
    fn check_process(
        &self,
        process: &ProcessDetails,
        audit_token: Option<&[u32; 8]>,
        role: Role,
    ) -> bool {
        self.0
            .verify_guest(process.identity.pid, audit_token, native_role(role))
            .is_ok()
    }
}

/// The update state machine of this service and the thread that ticks it.
struct Updates {
    runtime: Arc<Runtime>,
    stop: Arc<AtomicBool>,
    ticker: Option<std::thread::JoinHandle<()>>,
}

impl Drop for Updates {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(ticker) = self.ticker.take() {
            let _ = ticker.join();
        }
        self.runtime.stop();
        // A handed-off helper is left to finish; nothing else should still run.
        self.runtime.settled(std::time::Duration::from_secs(5));
        ops::unregister(self.runtime.home());
    }
}

/// The running channel, the listener whose socket it serves, and the update runtime.
pub struct Running {
    // Fields drop in order: the channel first, so no request reaches a stopped runtime.
    _handle: ChannelHandle,
    _updates: Updates,
    _listener: super::native_listener::NativeListener,
}

fn service_label(ctx: &Ctx) -> String {
    #[cfg(feature = "test-seams")]
    if let Some(label) = ctx
        .env
        .get(pacer_install::roots::TEST_SERVICE_LABEL_ENV)
        .filter(|v| !v.is_empty())
    {
        return label.clone();
    }
    let _ = ctx;
    pacer_install::roots::default_label().to_owned()
}

fn context(ctx: &Ctx, port: u16) -> Context {
    Context {
        home: ctx.home.clone(),
        pacer_home: ctx.pacer_home.clone(),
        port: Some(port.to_string()),
        label: service_label(ctx),
    }
}

fn log(line: &str) {
    eprintln!("{line}");
}

/// Builds the authority and the runtime, registers the runtime for `desktop.update.*` and
/// starts its one-second ticker.
fn updates(
    ctx: &Ctx,
    port: u16,
    version: &str,
    service: ProcessIdentity,
    code: Arc<dyn CodeIdentity>,
    verify_service: Arc<dyn Fn(bool) -> bool + Send + Sync>,
) -> std::io::Result<(Arc<Authority>, Updates)> {
    let executable = std::env::current_exe()?.canonicalize()?;
    let service_launch = executable.to_str().and_then(|exe| {
        native_tx::discover_service_launch(&ctx.pacer_home, exe, version, &service)
            .inspect_err(|_| log("pacer: desktop update launch discovery refused"))
            .ok()
            .flatten()
    });
    let authority = Authority::new(authority::Config {
        context: context(ctx, port),
        service: service.clone(),
        executable: executable.clone(),
        version: version.to_owned(),
        code: code.clone(),
        verify_service,
        service_launch,
    });
    let adapter = NativeAdapter {
        context: context(ctx, port),
        service: pacer_desktop_native::spawn::Service {
            pacer_home: ctx.pacer_home.clone(),
            user_home: ctx.home.clone(),
            port,
            identity: service,
            executable,
        },
        code,
        native: authority.clone(),
        log: Box::new(log),
    };
    let runtime = Runtime::with_log(
        ctx.pacer_home.clone(),
        Deps {
            native: authority.clone(),
            adapter: Some(Arc::new(adapter)),
            gate: Arc::new(Admission(ctx.pacer_home.clone())),
            publisher: Arc::new(Outbox(ctx.clone())),
            clock: Arc::new(SystemClock::new()),
            settings: Arc::new(HomeSettings(ctx.clone())),
            random: Arc::new(random_unit),
        },
        Box::new(log),
    );
    // A failed start leaves the runtime unavailable until the next start.
    let _ = runtime.start();
    ops::register(&runtime);
    let stop = Arc::new(AtomicBool::new(false));
    let ticker = {
        let runtime = runtime.clone();
        let stop = stop.clone();
        std::thread::Builder::new()
            .name("pacer-desktop-update-tick".into())
            .spawn(move || {
                while !stop.load(Ordering::SeqCst) {
                    runtime.tick();
                    for _ in 0..20 {
                        if stop.load(Ordering::SeqCst) {
                            return;
                        }
                        std::thread::sleep(std::time::Duration::from_millis(50));
                    }
                }
            })?
    };
    Ok((
        authority,
        Updates {
            runtime,
            stop,
            ticker: Some(ticker),
        },
    ))
}

/// An acknowledged `shutdown-service` stops this service the way launchd would: SIGTERM to
/// its own pid, which the serve loop handles as a normal shutdown.
fn shutdown() {
    let _ = nix::sys::signal::kill(nix::unistd::Pid::this(), nix::sys::signal::Signal::SIGTERM);
}

fn serve(
    listener: super::native_listener::NativeListener,
    ctx: &Ctx,
    port: u16,
    version: &str,
    own: ProcessIdentity,
    code: Arc<dyn CodeIdentity>,
    verify_service: Arc<dyn Fn(bool) -> bool + Send + Sync>,
) -> std::io::Result<Running> {
    let (authority, updates) = updates(
        ctx,
        port,
        version,
        own.clone(),
        code.clone(),
        verify_service.clone(),
    )?;
    let mut config = Config::new(port, own, version);
    config.verify_service = Box::new(move || verify_service(false));
    config.shutdown = Box::new(shutdown);
    config.log = Box::new(log);
    let handle = Channel::start(listener.listener().try_clone()?, config, code, authority)?;
    Ok(Running {
        _handle: handle,
        _updates: updates,
        _listener: listener,
    })
}

fn own_identity() -> std::io::Result<(ProcessIdentity, super::native_trust::ProcessIdentity)> {
    let own =
        ProcessIdentity::own().ok_or_else(|| std::io::Error::other("own process identity"))?;
    let process = super::native_trust::ProcessIdentity {
        pid: own.pid,
        boot_id: own.boot_id.clone(),
        birth: own.birth.clone(),
    };
    Ok((own, process))
}

/// Production `verifyService`: the registered launch agent runs exactly this executable for
/// this home, pacer home and port, and this process carries the CLI code requirement.
fn production_verify_service(
    trust: NativeTrust,
    ctx: &Ctx,
    port: u16,
    executable: PathBuf,
) -> Arc<dyn Fn(bool) -> bool + Send + Sync> {
    let context = context(ctx, port);
    Arc::new(move |coverage| {
        verify_service_gate(coverage, || {
            let canonical = |p: &str| Path::new(p).canonicalize().ok();
            let registration = std::fs::read_to_string(context.registration_path(&context.home))
                .ok()
                .and_then(|text| installation::parse_registration(&text, &context.label));
            let Some(registration) = registration else {
                return false;
            };
            canonical(&registration.argv[0]).as_deref() == Some(executable.as_path())
                && canonical(&registration.home) == context.home.canonicalize().ok()
                && canonical(&registration.pacer_home) == context.pacer_home.canonicalize().ok()
                && registration.port == port
                && trust.verify_current().is_ok()
        })
    })
}

/// Process coverage is not ported yet: every check that needs it (install authorisation,
/// lifecycle suppression, desktop and service shutdown) fails closed. Others run `check`.
fn verify_service_gate(coverage: bool, check: impl FnOnce() -> bool) -> bool {
    !coverage && check()
}

/// Starts the core-off channel when this build may serve one.
pub fn start(ctx: &Ctx, port: u16, version: &str) -> Option<Running> {
    #[cfg(feature = "test-seams")]
    if let Some(root) = std::env::var_os("PACER_TEST_SEAM_NATIVE_ROOT") {
        return match seam::start(Path::new(&root), ctx, port, version) {
            Ok(running) => Some(running),
            Err(error) => {
                eprintln!("pacer: native channel seam unavailable: {error}");
                None
            }
        };
    }
    // A test-seams build never opens the production channel.
    if !NATIVE_DESKTOP_UPDATES_IN_RELEASE || cfg!(feature = "test-seams") {
        return None;
    }
    let started = (|| -> std::io::Result<Option<Running>> {
        let Some(trust) = NativeTrust::compiled()? else {
            return Ok(None);
        };
        let (own, process) = own_identity()?;
        let executable = std::env::current_exe()?.canonicalize()?;
        let verify = production_verify_service(trust.clone(), ctx, port, executable);
        let listener =
            super::native_listener::NativeListener::bind(&ctx.pacer_home, port, &process)?;
        let code = Arc::new(TrustCode(trust));
        serve(listener, ctx, port, version, own, code, verify).map(Some)
    })();
    match started {
        Ok(running) => running,
        Err(error) => {
            eprintln!("pacer: native channel unavailable: {error}");
            None
        }
    }
}

#[cfg(feature = "test-seams")]
mod seam {
    use super::*;

    /// Peers are pinned to one executable path (`PACER_TEST_SEAM_NATIVE_PEER`) or to code under
    /// one directory of fixture bundles (`PACER_TEST_SEAM_NATIVE_APPS`).
    struct PathPins {
        peer: Option<PathBuf>,
        apps: Option<PathBuf>,
    }
    impl PathPins {
        fn allows(&self, path: &Path) -> bool {
            let Ok(path) = path.canonicalize() else {
                return false;
            };
            self.peer.as_deref() == Some(path.as_path())
                || self
                    .apps
                    .as_deref()
                    .is_some_and(|apps| path.starts_with(apps))
        }
    }
    impl CodeIdentity for PathPins {
        fn check_static(&self, path: &Path, _role: Role) -> bool {
            self.allows(path)
        }
        fn check_process(
            &self,
            process: &ProcessDetails,
            _token: Option<&[u32; 8]>,
            _role: Role,
        ) -> bool {
            self.allows(&process.executable)
        }
    }

    fn pinned(name: &str) -> Option<PathBuf> {
        std::env::var_os(name)
            .map(PathBuf::from)
            .and_then(|p| p.canonicalize().ok())
    }

    pub(super) fn start(
        root: &Path,
        ctx: &Ctx,
        port: u16,
        version: &str,
    ) -> std::io::Result<Running> {
        let (own, process) = own_identity()?;
        let listener = super::super::native_listener::NativeListener::bind_in(
            root,
            &ctx.pacer_home,
            port,
            &process,
        )?;
        let pins = PathPins {
            peer: pinned("PACER_TEST_SEAM_NATIVE_PEER"),
            apps: pinned("PACER_TEST_SEAM_NATIVE_APPS"),
        };
        // The seam's service is the unsigned test build, so it has no code identity to check;
        // the pins above stand in for peers. Production supplies `production_verify_service`.
        serve(
            listener,
            ctx,
            port,
            version,
            own,
            Arc::new(pins),
            Arc::new(|_| true),
        )
    }
}

#[cfg(test)]
mod verify_service_tests {
    use super::verify_service_gate;

    #[test]
    fn a_check_that_needs_process_coverage_is_refused_without_running_the_rest() {
        let mut ran = false;
        assert!(!verify_service_gate(true, || {
            ran = true;
            true
        }));
        assert!(!ran);
        assert!(verify_service_gate(false, || true));
        assert!(!verify_service_gate(false, || false));
    }
}
