//! The gate in front of the real service manager and the real-install guard.
//!
//! "Installed" is an identity: the running executable is the account's own `~/.local/bin/pacer`
//! or lies inside the real `/Applications/pacer.app/Contents`, and every root the verb acts on
//! is the account's own (HOME, PACER_HOME, the install dir and the app path). Anything else, a
//! development build, a fixture bundle, a temporary HOME or PACER_HOME, runs under the
//! real-install guard and gets a manager that refuses every call. `PACER_ALLOW_REAL_INSTALL=1`
//! lifts the guard for the maintainer but never lets temporary roots reach the real job.
//!
//! The real `Launchd` and `SystemdUser` can only be built with a [`Permit`], and only this
//! module can make one.
use crate::{
    guard::{ALLOW_ENV, Guard, RealInstall, account_home},
    roots::{DEFAULT_APP, InstallRoots},
    service_manager::{JobState, ServiceError, ServiceManager, service_manager},
};
use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
};

/// Proof that the gate approved building a real (or the recording) service manager.
pub(crate) struct Permit(());

#[cfg(test)]
pub(crate) fn test_permit() -> Permit {
    Permit(())
}

fn canonical(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// What the gate decided for one run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Decision {
    /// The verb may act on the real install without the guard.
    pub unguarded: bool,
    /// The real launchd or systemd may be built.
    pub real_manager: bool,
}

/// True when the executable is the account's own installed command or lies in the real bundle,
/// and is not a development build: a development binary symlinked or copied to the command
/// link has the link's identity but never acts as the installed pacer.
pub fn installed_identity(exe: &Path, home: &Path) -> bool {
    let real = RealInstall::at(home);
    let exe = canonical(exe);
    (exe == canonical(&real.cli) || exe.starts_with(canonical(&real.app).join("Contents")))
        && !crate::devbin::is_dev_binary(&exe, home)
}

/// True when every root the verb acts on is the account's own.
fn own_roots(roots: &InstallRoots, home: &Path) -> bool {
    let same = |a: &Path, b: &Path| a == b || canonical(a) == canonical(b);
    same(&roots.home, home)
        && same(&roots.pacer_home, &home.join(".pacer"))
        && same(&roots.bin_dir, &home.join(".local/bin"))
        && same(&roots.app, Path::new(DEFAULT_APP))
}

pub(crate) fn decide(
    env: &HashMap<String, String>,
    exe: &Path,
    roots: &InstallRoots,
    home: &Path,
) -> Decision {
    let own = own_roots(roots, home);
    let installed = installed_identity(exe, home);
    let allowed = env.get(ALLOW_ENV).is_some_and(|v| v == "1");
    Decision {
        unguarded: own && installed,
        real_manager: own && (installed || allowed),
    }
}

/// The guard for a user verb: off only for the installed binary acting on its own roots.
pub(crate) fn guard_for(
    env: &HashMap<String, String>,
    exe: &Path,
    roots: &InstallRoots,
) -> Result<Guard, String> {
    let guarded = Guard::from_env(env).map_err(|e| e.to_string())?;
    let home = account_home().map_err(|e| e.to_string())?;
    Ok(choose(decide(env, exe, roots, &home), guarded))
}

fn choose(decision: Decision, guarded: Guard) -> Guard {
    if decision.unguarded {
        Guard::user_verb_unguarded()
    } else {
        guarded
    }
}

/// The guard for writes to agent configuration and the data home (agent-connect, S4.5): off only
/// for the installed binary acting on the account's own roots, the same decision as a user verb.
/// Any other binary or root keeps the real-install guard, so a development build never writes the
/// maintainer's data home.
pub fn engine_guard(env: &HashMap<String, String>, exe: &Path) -> Result<Guard, String> {
    let roots = InstallRoots::resolve(env).map_err(|e| e.to_string())?;
    guard_for(env, exe, &roots)
}

/// A manager that refuses everything: what a run that must not reach launchd or systemd gets.
struct RefusedManager;

impl RefusedManager {
    fn refuse(what: &str) -> ServiceError {
        ServiceError::Failed(format!(
            "refusing to {what}: the real service manager is only used by the installed pacer \
             acting on the account's own HOME, PACER_HOME, install dir and app"
        ))
    }
}

impl ServiceManager for RefusedManager {
    fn kind(&self) -> &'static str {
        "refused"
    }
    fn bootstrap(&self, _: &str, _: &Path) -> Result<(), ServiceError> {
        Err(Self::refuse("register a service"))
    }
    fn bootout(&self, _: &str) -> Result<(), ServiceError> {
        Err(Self::refuse("remove a service"))
    }
    fn restart(&self, _: &str) -> Result<(), ServiceError> {
        Err(Self::refuse("restart a service"))
    }
    fn state(&self, _: &str) -> Result<JobState, ServiceError> {
        Err(Self::refuse("query a service"))
    }
}

/// The service manager for this run: the real one only when the gate says so, the recording
/// Fake for a `test-seams` build with `PACER_TEST_SERVICE_ROOT`, otherwise one that refuses.
pub fn manager_for(
    env: &HashMap<String, String>,
    guard: &Guard,
    roots: &InstallRoots,
    exe: &Path,
) -> Box<dyn ServiceManager> {
    #[cfg(feature = "test-seams")]
    if env
        .get(crate::service_manager::TEST_SERVICE_ROOT_ENV)
        .is_some_and(|v| !v.is_empty())
    {
        return service_manager(Permit(()), guard.clone(), env);
    }
    match account_home() {
        Ok(home) if decide(env, exe, roots, &home).real_manager => {
            service_manager(Permit(()), guard.clone(), env)
        }
        _ => Box::new(RefusedManager),
    }
}

#[cfg(test)]
mod tests;
