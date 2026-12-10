//! The CLI verbs that belong to the installation owner: the deference of `update` and
//! `service install|uninstall` when the desktop owns the installation, `--release-ownership`,
//! and `uninstall --all`. Everything else a verb does (S4.1, S4.7) is not here.
use crate::{
    devbin,
    guard::Guard,
    handback::{Handback, Outcome, ServiceReregister},
    owner,
    roots::InstallRoots,
    service_manager::{JobState, ServiceError, ServiceManager, service_manager},
    uninstall::{self, RecordedFiles, Uninstall},
    work::TaskStoreProbe,
};
use std::{
    collections::HashMap,
    io::{BufRead, IsTerminal, Write},
    path::Path,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

const UPDATE_USAGE: &str = "usage: pacer update [--check [--json]] [--to <version>] [--base <url>] [--no-restart] [--no-reinstall] [--release-ownership [--force]]";
const DELEGATED_REFUSAL: &str = "upgrades are not allowed from a delegated task";

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

/// An installed binary: in the account's own `~/.local/bin` or inside a `.app` bundle.
fn is_installed_binary(exe: &Path) -> bool {
    let canonical = std::fs::canonicalize(exe).unwrap_or_else(|_| exe.to_path_buf());
    !devbin::is_dev_binary(exe)
        && (crate::guard::account_home()
            .map(|home| canonical.starts_with(home.join(".local/bin")))
            .unwrap_or(false)
            || canonical.to_string_lossy().contains(".app/Contents/"))
}

/// The guard for a user verb. Guarded by default: only an installed binary acts on its
/// installation without the real-install guard. A build under any other path, however it is
/// named, runs under the guard and cannot touch the real install unless
/// `PACER_ALLOW_REAL_INSTALL=1`.
fn guard_for(env: &HashMap<String, String>, exe: &Path) -> Result<Guard, String> {
    let guarded = Guard::from_env(env).map_err(|e| e.to_string())?;
    Ok(if is_installed_binary(exe) {
        Guard::user_verb_unguarded()
    } else {
        guarded
    })
}

/// A manager that refuses everything: what a run that must not reach launchd or systemd gets.
struct RefusedManager;

impl RefusedManager {
    fn refuse(what: &str) -> ServiceError {
        ServiceError::Failed(format!(
            "refusing to {what}: the real service manager is only used by the installed pacer \
             with the account's own HOME and PACER_HOME (or PACER_ALLOW_REAL_INSTALL=1)"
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

/// The service manager for this run. launchctl and systemctl are reached only when the
/// installed binary runs with the account's own HOME and PACER_HOME, or when the maintainer set
/// `PACER_ALLOW_REAL_INSTALL=1`; a `test-seams` build with `PACER_TEST_SERVICE_ROOT` gets the
/// recording Fake. Anything else (a development build, a temporary HOME) gets a manager that
/// refuses every call, so no test can reach the real job.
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
        return service_manager(guard.clone(), env);
    }
    let own_home = crate::guard::account_home()
        .is_ok_and(|home| roots.home == home && roots.pacer_home == home.join(".pacer"));
    let allowed = env.get(crate::guard::ALLOW_ENV).is_some_and(|v| v == "1");
    if (own_home && is_installed_binary(exe)) || allowed {
        service_manager(guard.clone(), env)
    } else {
        Box::new(RefusedManager)
    }
}

/// The desktop identifier whose consent file marks a desktop-owned install. A fixture build
/// names its own through the `test-seams` variable; a release build ignores it.
fn desktop_identifier(env: &HashMap<String, String>) -> String {
    #[cfg(feature = "test-seams")]
    if let Some(id) = env
        .get("PACER_TEST_DESKTOP_IDENTIFIER")
        .filter(|v| !v.is_empty())
    {
        return id.clone();
    }
    let _ = env;
    owner::DESKTOP_IDENTIFIER.to_owned()
}

fn emit(outcome: Outcome) -> i32 {
    if !outcome.out.is_empty() {
        println!("{}", outcome.out);
    }
    if !outcome.err.is_empty() {
        eprintln!("{}", outcome.err);
    }
    outcome.code
}

struct UpdateFlags {
    check: bool,
    release: bool,
    force: bool,
}

fn parse_update(args: &[String]) -> Result<UpdateFlags, String> {
    let release = args.iter().any(|a| a == "--release-ownership");
    let mut flags = UpdateFlags {
        check: false,
        release,
        force: false,
    };
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        match arg.as_str() {
            "--check" => flags.check = true,
            "--json" | "--no-restart" | "--no-reinstall" | "--release-ownership" => {}
            "--force" if release => flags.force = true,
            "--to" | "--base" => {
                if rest.next().is_none() {
                    return Err(UPDATE_USAGE.into());
                }
            }
            _ => return Err(UPDATE_USAGE.into()),
        }
    }
    Ok(flags)
}

fn release_ownership(
    env: &HashMap<String, String>,
    exe: &Path,
    roots: &InstallRoots,
    guard: &Guard,
    force: bool,
) -> Outcome {
    let manager = manager_for(env, guard, roots, exe);
    let path_env = format!(
        "{}:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin",
        roots.bin_dir.display()
    );
    let service = ServiceReregister {
        roots,
        guard,
        manager: manager.as_ref(),
        path_env: &path_env,
        wait: Duration::from_secs(10),
    };
    let work = TaskStoreProbe {
        roots,
        include_queued: false,
    };
    let identifier = desktop_identifier(env);
    Handback {
        roots,
        guard,
        env,
        work: &work,
        service: &service,
        desktop_identifier: &identifier,
        now: now(),
        force,
    }
    .run()
}

/// Runs the owner-related part of a verb. `Some(code)` when it answered; `None` when the verb
/// is not one of these (or has nothing to say about ownership) and the caller carries on.
pub fn run(args: &[String], env: &HashMap<String, String>, exe: &Path) -> Option<i32> {
    let verb = args.first()?.as_str();
    let sub = args.get(1).map(String::as_str);
    let relevant = match verb {
        "update" => true,
        "service" => matches!(sub, Some("install" | "uninstall")),
        "uninstall" => args.iter().any(|a| a == "--all"),
        _ => false,
    };
    if !relevant {
        return None;
    }
    let setup = InstallRoots::resolve(env)
        .map_err(|e| e.to_string())
        .and_then(|roots| guard_for(env, exe).map(|guard| (roots, guard)));
    let (roots, guard) = match setup {
        Ok(pair) => pair,
        Err(e) => {
            eprintln!("pacer: {e}");
            return Some(1);
        }
    };
    let executor = env.get("PACER_ROLE").is_some_and(|r| r == "executor");
    // A desktop that consented before the owner record existed gets one, once.
    let _ = owner::migrate_consented_desktop(&guard, &roots, env, &desktop_identifier(env), now());
    match verb {
        "update" => {
            let flags = match parse_update(&args[1..]) {
                Ok(flags) => flags,
                Err(usage) => {
                    eprintln!("{usage}");
                    return Some(2);
                }
            };
            if !flags.check && executor {
                eprintln!("pacer update: {DELEGATED_REFUSAL}");
                return Some(2);
            }
            if flags.release {
                return Some(emit(release_ownership(
                    env,
                    exe,
                    &roots,
                    &guard,
                    flags.force,
                )));
            }
            if !flags.check
                && let Some(refusal) = owner::owner_refusal(&roots, "update", env, exe)
            {
                eprintln!("{refusal}");
                return Some(2);
            }
            None
        }
        "service" => {
            if executor {
                eprintln!("pacer service: {DELEGATED_REFUSAL}");
                return Some(2);
            }
            let release = args.iter().any(|a| a == "--release-ownership");
            if sub == Some("install") && release {
                let force = args.iter().any(|a| a == "--force");
                return Some(emit(release_ownership(env, exe, &roots, &guard, force)));
            }
            if let Some(refusal) = owner::owner_refusal(&roots, "service", env, exe) {
                eprintln!("{refusal}");
                return Some(2);
            }
            None
        }
        _ => {
            let parsed = match uninstall::parse_args(&args[1..]) {
                Ok(parsed) => parsed,
                Err(usage) => {
                    eprintln!("{usage}");
                    return Some(2);
                }
            };
            let manager = manager_for(env, &guard, &roots, exe);
            let work = TaskStoreProbe {
                roots: &roots,
                include_queued: true,
            };
            let cleanup = RecordedFiles {
                roots: &roots,
                guard: &guard,
            };
            let tty = std::io::stdin().is_terminal();
            let confirm = |question: &str| {
                let mut stdout = std::io::stdout();
                let _ = write!(stdout, "{question}");
                let _ = stdout.flush();
                let mut line = String::new();
                let _ = std::io::stdin().lock().read_line(&mut line);
                matches!(line.trim().to_lowercase().as_str(), "y" | "yes")
            };
            let print = |text: &str| println!("{text}");
            Some(emit(
                Uninstall {
                    roots: &roots,
                    guard: &guard,
                    env,
                    current_exe: exe,
                    work: &work,
                    agent: &cleanup,
                    manager: manager.as_ref(),
                    args: parsed,
                    tty,
                    confirm: &confirm,
                    print: &print,
                }
                .run(),
            ))
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::testkit::world;

    /// The incident: a development binary in a directory that is not named `target`, with a
    /// temporary HOME. It must never be handed the real launchd or systemd.
    #[test]
    fn a_dev_binary_outside_a_target_dir_with_a_temp_home_gets_a_refusing_manager() {
        let w = world();
        let exe = w.dir.path().join("cache/pacer-cargo-target/debug/pacer");
        std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
        std::fs::write(&exe, "x").unwrap();
        assert!(!is_installed_binary(&exe));
        let manager = manager_for(&w.env, &w.guard, &w.roots, &exe);
        assert_eq!(manager.kind(), "refused");
        for result in [
            manager.bootstrap("com.pacer.serve", &w.roots.cli).is_err(),
            manager.bootout("com.pacer.serve").is_err(),
            manager.restart("com.pacer.serve").is_err(),
            manager.state("com.pacer.serve").is_err(),
        ] {
            assert!(result);
        }
    }

    #[test]
    fn even_an_installed_looking_binary_gets_no_real_manager_under_a_temp_home() {
        let w = world();
        let exe = w.roots.app_cli();
        w.app();
        assert_eq!(
            manager_for(&w.env, &w.guard, &w.roots, &exe).kind(),
            "refused"
        );
    }

    #[test]
    fn the_guard_for_a_non_installed_binary_protects_the_real_install() {
        let w = world();
        let exe = w.dir.path().join("anywhere/pacer");
        std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
        std::fs::write(&exe, "x").unwrap();
        let guard = guard_for(&w.env, &exe).unwrap();
        assert!(guard.check_label("com.pacer.serve", "x").is_err());
    }
}
