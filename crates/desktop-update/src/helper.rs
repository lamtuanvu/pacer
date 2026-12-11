//! The production [`Adapter`]: runs one command in a freshly verified helper
//! (`createNativePipeFactory`, `nativeHelperIdentity` and `nativeRecoveryHelper` in
//! `src/update/desktop/native-provider.ts`, `runAdapterCommand` in `adapter.ts`).
//!
//! A command needs a live, re-verified desktop session of its installation. A fresh command
//! copies the bundled helper of that installation into a private command directory (both
//! copies must pass the helper code requirement). Once a transaction was prepared, recovery
//! runs the helper image pinned into the transaction instead, so the updater key that
//! authorised the install also resolves it.
use crate::deps::{Adapter, AdapterRequest, Failure, Hooks, Native, Reason};
use crate::installation::{self, Context};
use crate::native_tx;
use crate::record::{self, Phase};
use pacer_desktop_native::adapter::{
    AdapterCommand, AdapterFrame, Binding, Channel, Command, Installation,
};
use pacer_desktop_native::peer::CodeIdentity;
use pacer_desktop_native::pipe::{self, HelperIdentity, Options};
use pacer_desktop_native::spawn::{self, Service, SpawnError, Staged};
use pacer_desktop_native::{IDENTIFIERS, journal};
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub struct NativeAdapter {
    pub context: Context,
    pub service: Service,
    pub code: Arc<dyn CodeIdentity>,
    pub native: Arc<dyn Native>,
    pub log: Box<dyn Fn(&str) + Send + Sync>,
}

fn spawn_failure(error: &SpawnError) -> Failure {
    let mut failure = Failure::new(match error {
        SpawnError::DataFolder | SpawnError::Integrity => Reason::Integrity,
        SpawnError::Storage => Reason::Storage,
        SpawnError::Unavailable => Reason::Unavailable,
    });
    failure.data_folder = *error == SpawnError::DataFolder;
    failure
}

/// `nativeHelperIdentity`: the installation must be unchanged but for its version.
fn helper_identity(context: &Context, original: &Installation) -> Option<HelperIdentity> {
    let current = installation::inspect(context, Path::new(&original.app_path)).ok()?;
    let mut same = current.clone();
    same.version.clone_from(&original.version);
    (same == *original).then_some(HelperIdentity {
        version: current.version,
        bundle_id: current.bundle_id,
        arch: current.arch,
    })
}

/// `nativeRecoveryHelper`: the private helper image the transaction pinned, checked by digest.
pub fn recovery_helper(
    home: &Path,
    installation_id: &str,
    transaction_id: &str,
) -> Result<(PathBuf, HelperIdentity), Failure> {
    let integrity = || Failure::new(Reason::Integrity);
    let tx = native_tx::read(home, installation_id, transaction_id)
        .or_else(|_| native_tx::read_cleanup(home, installation_id, transaction_id))
        .map_err(|_| integrity())?;
    let job = &tx.manifest["recoveryJob"];
    let asset = &job["helper"];
    let ok = job.is_object()
        && pacer_desktop_native::validate::only_keys(asset, &["relativePath", "sha256"])
        && asset["relativePath"] == "pacer-update-helper";
    let sha = asset["sha256"]
        .as_str()
        .filter(|_| ok)
        .ok_or_else(integrity)?;
    let path = journal::recovery_helper(&tx.dir, sha).map_err(|_| integrity())?;
    Ok((
        path,
        HelperIdentity {
            version: tx.target.version.clone(),
            bundle_id: tx.target.bundle_id.clone(),
            arch: tx.target.arch,
        },
    ))
}

fn reason(failure: pipe::Failure) -> Reason {
    match failure {
        pipe::Failure::Unavailable => Reason::Unavailable,
        pipe::Failure::Protocol => Reason::Protocol,
        pipe::Failure::Closed => Reason::Closed,
        pipe::Failure::Cancelled => Reason::Cancelled,
        pipe::Failure::Timeout => Reason::Timeout,
        pipe::Failure::Remote(_) => Reason::Remote,
    }
}

impl NativeAdapter {
    /// Which helper runs the command: the transaction's pinned image once a transaction was
    /// prepared, else a fresh copy of the bundled helper.
    fn helper(
        &self,
        installation_id: &str,
        target: &Installation,
    ) -> Result<(PathBuf, Option<Staged>, HelperIdentity), Failure> {
        let home = &self.context.pacer_home;
        let value =
            record::read(home, installation_id).map_err(|_| Failure::new(Reason::Unavailable))?;
        if let Some(tx) = value.transaction_id.as_deref()
            && value.phase.open_transaction()
        {
            let prepared = home
                .join("desktop-updates/native")
                .join(installation_id)
                .join(tx)
                .join("prepared.json");
            if value.phase != Phase::Reserved || prepared.exists() {
                let (path, identity) = recovery_helper(home, installation_id, tx)?;
                return Ok((path, None, identity));
            }
        }
        let identity = helper_identity(&self.context, target)
            .ok_or_else(|| Failure::new(Reason::Integrity))?;
        let staged = spawn::stage(
            home,
            installation_id,
            Path::new(&target.app_path),
            self.code.as_ref(),
        )
        .map_err(|e| spawn_failure(&e))?;
        Ok((staged.helper.clone(), Some(staged), identity))
    }
}

impl Adapter for NativeAdapter {
    fn capable(&self, command: &str) -> bool {
        matches!(
            command,
            "check" | "download" | "install" | "recover" | "adopt" | "recover-adoption"
        )
    }

    fn run(&self, request: &AdapterRequest, hooks: Hooks<'_>) -> Result<AdapterFrame, Failure> {
        let cancel = hooks.cancel;
        self.run_inner(request, hooks, &|_, target| {
            self.open_pipe(request, target, cancel)
        })
    }
}

impl NativeAdapter {
    fn open_pipe(
        &self,
        request: &AdapterRequest,
        target: &Installation,
        cancel: &std::sync::atomic::AtomicBool,
    ) -> Result<pipe::HelperPipe, Failure> {
        let installation_id = request.installation_id();
        let unavailable = || Failure::new(Reason::Unavailable);
        let (helper, staged, identity) = if matches!(
            request,
            AdapterRequest::Adopt { .. } | AdapterRequest::RecoverAdoption { .. }
        ) {
            let record = crate::adopt::store::read(&self.context.pacer_home, installation_id)
                .map_err(|_| unavailable())?
                .ok_or_else(unavailable)?;
            let prepared = self
                .context
                .pacer_home
                .join("desktop-updates/native")
                .join(installation_id)
                .join(&record.transaction_id)
                .join("adoption-prepared.json");
            if record.phase != "reserved" || prepared.exists() {
                let tx = crate::adopt::native::read(
                    &self.context.pacer_home,
                    installation_id,
                    &record.transaction_id,
                    false,
                )
                .or_else(|_| {
                    crate::adopt::native::read(
                        &self.context.pacer_home,
                        installation_id,
                        &record.transaction_id,
                        true,
                    )
                })
                .map_err(|_| Failure::new(Reason::Integrity))?;
                let sha = tx.manifest["recoveryJob"]["helper"]["sha256"]
                    .as_str()
                    .ok_or_else(unavailable)?;
                let path = journal::recovery_helper(&tx.dir, sha)
                    .map_err(|_| Failure::new(Reason::Integrity))?;
                let target = &record.authority.target;
                (
                    path,
                    None,
                    HelperIdentity {
                        version: target.version.clone(),
                        bundle_id: target.bundle_id.clone(),
                        arch: target.arch,
                    },
                )
            } else {
                let identity = helper_identity(&self.context, &record.authority.target)
                    .ok_or_else(unavailable)?;
                let staged = spawn::stage(
                    &self.context.pacer_home,
                    installation_id,
                    Path::new(&record.authority.target.app_path),
                    self.code.as_ref(),
                )
                .map_err(|e| spawn_failure(&e))?;
                (staged.helper.clone(), Some(staged), identity)
            }
        } else {
            self.helper(installation_id, target)?
        };
        if cancel.load(std::sync::atomic::Ordering::SeqCst) {
            if let Some(staged) = staged {
                let _ = std::fs::remove_dir_all(&staged.directory);
            }
            return Err(Failure::new(Reason::Cancelled));
        }
        let (helper_pipe, _process) =
            spawn::spawn(&helper, staged, &self.service, identity, self.code.as_ref())
                .map_err(|e| spawn_failure(&e))?;
        Ok(helper_pipe)
    }

    /// Substitute only the spawned helper transport; command, grant and frame handling stay real.
    #[cfg(feature = "test-seams")]
    pub fn run_with_pipe(
        &self,
        request: &AdapterRequest,
        hooks: Hooks<'_>,
        open: &dyn Fn(&AdapterCommand, &Installation) -> Result<pipe::HelperPipe, Failure>,
    ) -> Result<AdapterFrame, Failure> {
        self.run_inner(request, hooks, open)
    }

    fn run_inner(
        &self,
        request: &AdapterRequest,
        hooks: Hooks<'_>,
        open: &dyn Fn(&AdapterCommand, &Installation) -> Result<pipe::HelperPipe, Failure>,
    ) -> Result<AdapterFrame, Failure> {
        let installation_id = request.installation_id();
        let unavailable = || Failure::new(Reason::Unavailable);
        let cancelled = || hooks.cancel.load(std::sync::atomic::Ordering::SeqCst);
        let session = self
            .native
            .sessions()
            .into_iter()
            .find(|s| s.installation.id == installation_id)
            .ok_or_else(unavailable)?;
        self.native.reverify(&session).map_err(|_| unavailable())?;
        if cancelled() {
            return Err(Failure::new(Reason::Cancelled));
        }
        let (revision, transaction_id, command) = match request {
            AdapterRequest::Check {
                revision, nightly, ..
            } => (
                *revision,
                None,
                Command::Check {
                    channel: if *nightly {
                        Channel::Nightly
                    } else {
                        Channel::Stable
                    },
                },
            ),
            AdapterRequest::Download {
                revision,
                candidate,
                ..
            } => (
                *revision,
                None,
                Command::Download {
                    candidate: candidate.clone(),
                },
            ),
            AdapterRequest::Install {
                revision,
                transaction_id,
                candidate,
                target,
                ..
            } => (
                *revision,
                Some(transaction_id.as_str()),
                Command::Install {
                    candidate: candidate.clone(),
                    target: target.clone(),
                },
            ),
            AdapterRequest::Adopt {
                revision,
                transaction_id,
                target,
                ..
            } => (
                *revision,
                Some(transaction_id.as_str()),
                Command::Adopt {
                    target: target.clone(),
                },
            ),
            AdapterRequest::RecoverAdoption {
                revision,
                transaction_id,
                ..
            } => (
                *revision,
                Some(transaction_id.as_str()),
                Command::RecoverAdoption,
            ),
            AdapterRequest::Recover {
                revision,
                transaction_id,
                ..
            } => (*revision, Some(transaction_id.as_str()), Command::Recover),
        };
        let binding =
            Binding::fresh(installation_id, transaction_id, revision).map_err(|_| unavailable())?;
        let command = AdapterCommand { binding, command };
        if !command.valid(&IDENTIFIERS) {
            return Err(Failure::new(Reason::Protocol));
        }
        if cancelled() {
            return Err(Failure::new(Reason::Cancelled));
        }
        let helper_pipe = open(&command, &session.installation)?;
        let Hooks {
            cancel,
            on_progress,
            authorize,
            on_authorized,
        } = hooks;
        // An authorisation error closes the command like a refusal: nothing is written.
        let mut authorize = |prepared: &pipe::Prepared| authorize(prepared).unwrap_or(false);
        let mut on_authorized = |_: &AdapterFrame| on_authorized();
        let mut options = Options::for_command(&command.command);
        options.cancel = Some(cancel);
        options.on_progress = Some(on_progress);
        if command.command.authorizes() {
            options.authorize = Some(&mut authorize);
            options.on_authorized = Some(&mut on_authorized);
        }
        pipe::run(helper_pipe, &command, &IDENTIFIERS, options).map_err(|error| {
            if let Some(line) = error.log_line(command.command.name()) {
                (self.log)(&line);
            }
            Failure {
                reason: reason(error.reason),
                handoff: error.handoff,
                before_frames: error.before_frames,
                data_folder: false,
            }
        })
    }
}
