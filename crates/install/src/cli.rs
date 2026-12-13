//! The CLI verbs that belong to the installation owner: the deference of `update` and
//! `service install|uninstall` when the desktop owns the installation, `--release-ownership`,
//! and `uninstall --all`. Everything else a verb does (S4.1, S4.7) is not here.
use crate::{
    gate::{guard_for, manager_for},
    guard::Guard,
    handback::{Handback, Outcome, ServiceReregister},
    owner,
    roots::InstallRoots,
    service::{Setup, verbs as service_verbs},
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

/// Ask `question` on the terminal; only `y` or `yes` agrees.
fn ask(question: &str) -> bool {
    let mut stdout = std::io::stdout();
    let _ = write!(stdout, "{question}");
    let _ = stdout.flush();
    let mut line = String::new();
    let _ = std::io::stdin().lock().read_line(&mut line);
    matches!(line.trim().to_lowercase().as_str(), "y" | "yes")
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
/// `executor` is the caller's TS-equivalent session decision, including task worktree cwd.
pub fn run(
    args: &[String],
    env: &HashMap<String, String>,
    exe: &Path,
    executor: bool,
) -> Option<i32> {
    let verb = args.first()?.as_str();
    let relevant = match verb {
        "update" => true,
        "service" | "_service-reload" => true,
        "uninstall" => args.iter().any(|a| a == "--all"),
        _ => false,
    };
    if !relevant {
        return None;
    }
    // The caller uses the shared TS-equivalent role/grant/cwd session detection.
    // Refuse before even resolving the installation guard, let alone migrating ownership.
    let mutating = match verb {
        "update" => parse_update(&args[1..]).is_ok_and(|flags| !flags.check),
        "service" => service_verbs::parse(&args[1..]).is_ok_and(|verb| {
            !matches!(
                verb,
                service_verbs::Verb::Status { .. } | service_verbs::Verb::Logs { .. }
            )
        }),
        "_service-reload" => true,
        _ => false,
    };
    if executor && mutating {
        eprintln!("pacer {verb}: {DELEGATED_REFUSAL}");
        return Some(2);
    }
    let setup = InstallRoots::resolve(env)
        .map_err(|e| e.to_string())
        .and_then(|roots| guard_for(env, exe, &roots).map(|guard| (roots, guard)));
    let (roots, guard) = match setup {
        Ok(pair) => pair,
        Err(e) => {
            eprintln!("pacer: {e}");
            return Some(1);
        }
    };
    // A desktop that consented before the owner record existed gets one, once. Only a verb
    // that is about to change the installation looks (not `update --check`, not `uninstall`).
    let migrate = || {
        let _ =
            owner::migrate_consented_desktop(&guard, &roots, env, &desktop_identifier(env), now());
    };
    match verb {
        "update" => {
            let flags = match parse_update(&args[1..]) {
                Ok(flags) => flags,
                Err(usage) => {
                    eprintln!("{usage}");
                    return Some(2);
                }
            };
            if !flags.check {
                migrate();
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
        "_service-reload" => {
            let manager = manager_for(env, &guard, &roots, exe);
            let setup = Setup {
                roots,
                guard,
                manager,
                env: env.clone(),
                exe: exe.to_path_buf(),
            };
            Some(service_verbs::run_reload(&setup, &args[1..]))
        }
        "service" => {
            let verb = match service_verbs::parse(&args[1..]) {
                Ok(verb) => verb,
                Err(usage) => {
                    eprintln!("{usage}");
                    return Some(2);
                }
            };
            use service_verbs::Verb;
            let owned = matches!(verb, Verb::Install { .. } | Verb::Uninstall { .. });
            if owned {
                migrate();
            }
            if let Verb::Install {
                release: true,
                force,
                ..
            } = verb
            {
                return Some(emit(release_ownership(env, exe, &roots, &guard, force)));
            }
            if owned && let Some(refusal) = owner::owner_refusal(&roots, "service", env, exe) {
                eprintln!("{refusal}");
                return Some(2);
            }
            let manager = manager_for(env, &guard, &roots, exe);
            let setup = Setup {
                roots,
                guard,
                manager,
                env: env.clone(),
                exe: exe.to_path_buf(),
            };
            let tty = std::io::stdin().is_terminal();
            Some(emit(service_verbs::run(&setup, verb, tty, &ask, now())))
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
            let confirm = ask;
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
