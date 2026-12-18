use crate::core_exec::{CoreMissing, CoreMode, child_env, core_mode, exec_core, resolve_core};
use crate::{
    env::CliEnv,
    router::{Outcome, route},
    table::VERBS,
};
use std::collections::HashMap;

mod guard;

/// The installed session hook, which the core answers silently under a work grant.
fn is_status_hook(args: &[String]) -> bool {
    matches!(args, [_, flag, planner] if flag == "--hook"
        && matches!(planner.as_str(), "claude-code" | "codex" | "cursor" | "opencode"))
}

/// Runs one command. A plugin the verb started in this process is stopped before this returns,
/// so no child outlives the CLI.
pub fn main(argv: Vec<String>) -> i32 {
    let code = run(argv);
    pacer_planner_host::cli::shutdown();
    code
}

fn run(argv: Vec<String>) -> i32 {
    let args = argv.get(1..).unwrap_or_default();
    if args.first().is_some_and(|arg| arg == "_workflow-git") {
        return pacer_workflow_run::git_helper(&args[1..]);
    }
    let version = option_env!("PACER_BUILD_VERSION").unwrap_or(env!("CARGO_PKG_VERSION"));
    if args.len() == 1 && args[0] == "--pacer-component-descriptor" {
        println!("{}", component_descriptor(version));
        return 0;
    }
    if std::env::var_os("PACER_WORK_GRANT").is_some()
        && args.first().is_some_and(|a| a == "status")
        && !is_status_hook(args)
    {
        eprintln!("pacer: work grants cannot read global status");
        return 2;
    }
    if args.len() == 1 && matches!(args[0].as_str(), "--version" | "version") {
        println!(
            "pacer {}",
            option_env!("PACER_BUILD_VERSION").unwrap_or(env!("CARGO_PKG_VERSION"))
        );
        return 0;
    }
    if args.first().is_some_and(|a| a == "status") && args.iter().any(|a| a == "--line") {
        return crate::status_line::run(&args[1..]);
    }
    if args.first().is_some_and(|a| a == "guard")
        && std::env::var_os("PACER_INTERNAL_NATIVE_BOOTSTRAP").is_none()
        && std::env::var("PACER_ROLE").is_ok_and(|v| v == "executor")
        && std::env::var("PACER_ENFORCEMENT_MODE").is_ok_and(|v| v == "strict")
    {
        return guard::run(&args[1..]);
    }
    if let Some(code) = crate::commands::hooks::dispatch(args) {
        return code;
    }
    let exe = match std::env::current_exe().and_then(|p| p.canonicalize()) {
        Ok(exe) => exe,
        Err(error) => {
            eprintln!("pacer: could not locate executable: {error}");
            return 1;
        }
    };
    let env: HashMap<String, String> = std::env::vars().collect();
    if let Some(cmd) = args.first().map(String::as_str)
        && matches!(cmd, "_session" | "_session-hook")
    {
        return dispatch_session(cmd, &args[1..], &env, version);
    }
    if let Some(cmd) = args.first().map(String::as_str)
        && matches!(cmd, "_attempt" | "_attempt-exec")
    {
        return pacer_exec::wrapper::main(cmd, &args[1..], &pacer_agents::registry());
    }
    if args.first().is_some_and(|a| a == "_update-apply") {
        let ctx = pacer_foundation::Ctx::from_env();
        return match pacer_update::job::child(&ctx, &args[1..]) {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("pacer update: {e}");
                1
            }
        };
    }
    // The installer's detached helper is private plumbing, outside the public command table.
    // Its install gate still checks roots, identity and executor refusals before any effect.
    if args.first().is_some_and(|arg| arg == "_service-reload") {
        return run_install(args, &env, &exe).unwrap_or(2);
    }
    if args.first().is_some_and(|word| word == "mcp") {
        if args.len() > 2 || args.get(1).is_some_and(|flag| flag != "--assistant") {
            eprintln!("usage: pacer mcp [--assistant]");
            return 2;
        }
        return pacer_server::mcp_server::run_mode_blocking(
            child_env(&env, &exe),
            version,
            args.len() == 2,
        );
    }
    let mode = match core_mode(&env) {
        Ok(mode) => mode,
        Err(error) => {
            eprintln!("pacer: {error}");
            return 2;
        }
    };
    pacer_foundation::core_off::set_off(mode == CoreMode::Off);
    // The table answers native rows, refuses a caller its role does not allow and rejects an
    // unknown verb. Only the rows without a handler pass to the paths below.
    {
        let mut cli_env = CliEnv::from_vars(env.clone());
        cli_env.core = mode != CoreMode::Off;
        if let Outcome::Done(code) = route(VERBS, args, &cli_env) {
            return code;
        }
    }
    if args
        .first()
        .is_some_and(|a| matches!(a.as_str(), "setup" | "init"))
    {
        return crate::verbs::setup::run(&args[1..], &env);
    }
    // Validate update arguments before owner migration or any other installation effect.
    if args.first().is_some_and(|a| a == "update") {
        if let Err(e) = pacer_update::options::Options::parse(&args[1..]) {
            eprintln!("{e}");
            return 2;
        }
        if !args.iter().any(|a| a == "--check") {
            let cli = CliEnv::from_vars(env.clone());
            let cwd = std::env::current_dir().unwrap_or_default();
            if crate::caller_policy::executor_session_by_role(&cli, &cwd) {
                eprintln!("pacer update: upgrades are not allowed from a delegated task");
                return 2;
            }
        }
    }
    if !cfg!(feature = "core")
        && mode == CoreMode::Off
        && (args.first().is_some_and(|a| a == "serve")
            || args.starts_with(&["integrations".into(), "refresh".into()]))
        && let Err(error) = pacer_install::upgrade::first_start(&env, &exe)
    {
        eprintln!("pacer: upgrade migration: {error}");
        return 1;
    }
    // S4 verbs share their native implementation with and without the companion core.
    // Installation ownership must be checked before any fallback or self-repair.
    if let Some(code) = run_install(args, &env, &exe) {
        return code;
    }
    if args.first().is_some_and(|a| a == "update") {
        return crate::verbs::update::run(&args[1..], &env, &exe, version);
    }
    if let Some(code) = crate::verbs::agents::run(args, &env) {
        return code;
    }
    if args.first().is_some_and(|arg| arg == "doctor") {
        pacer_planner_host::cli::register_doctor();
        return pacer_doctor::cli::run(&args[1..], &env);
    }
    if args.first().is_some_and(|arg| arg == "open") {
        return crate::verbs::open::run(&args[1..], &env);
    }
    if args.first().is_some_and(|arg| arg == "desktop-update")
        && let Some(code) = crate::verbs::desktop_update::run(&args[1..], &env)
    {
        return code;
    }
    if mode == CoreMode::Off {
        return run_core_off(args, &env, &exe, version);
    }
    if args.first().is_some_and(|arg| arg == "self-repair") {
        let base = match args {
            [_] => env
                .get("PACER_RELEASE_BASE")
                .map(String::as_str)
                .unwrap_or(""),
            [_, flag, base] if flag == "--base" => base,
            _ => {
                eprintln!("usage: pacer self-repair [--base <url>]");
                return 2;
            }
        };
        return match crate::self_repair::repair(&exe, version, base) {
            Ok(path) => {
                println!("pacer-core {version} ready at {}", path.display());
                0
            }
            Err(error) => {
                eprintln!("pacer: self-repair failed: {error}");
                1
            }
        };
    }
    if !env.contains_key("PACER_CORE_ARGV")
        && !crate::core_exec::is_bundled_executable(&exe)
        && env.get("PACER_NO_SELF_REPAIR").is_none_or(|s| s != "1")
    {
        let core = exe.with_file_name("pacer-core");
        let assistant = exe.with_file_name("pacer-assistant-pacer");
        // Restore a stale installed assistant even when core is current; a missing
        // assistant is restored by explicit `self-repair` or update.apply (ADR 0031).
        let assistant_stale = assistant.is_file()
            && crate::self_repair::core_version(&assistant).as_deref() != Some(version);
        if !crate::self_repair::is_current(&core, version, &env) || assistant_stale {
            eprintln!(
                "pacer: installing {} {version}…",
                if assistant_stale && crate::self_repair::is_current(&core, version, &env) {
                    "pacer-assistant-pacer"
                } else {
                    "pacer-core"
                }
            );
            let base = env
                .get("PACER_RELEASE_BASE")
                .map(String::as_str)
                .unwrap_or("");
            if let Err(error) = crate::self_repair::repair(&exe, version, base) {
                eprintln!("pacer: self-repair failed: {error}");
                if !core.is_file() {
                    eprintln!(
                        "pacer: pacer-core is missing next to {}. Reinstall pacer",
                        exe.display()
                    );
                }
                return 1;
            }
            let _ = crate::self_repair::is_current(&core, version, &env);
        }
    }
    match resolve_core(&env, &exe) {
        Ok(core) => {
            let mut child = child_env(&env, &exe);
            // The core consumes this input before the guard can run. Preserve it
            // only for this command so its startup validation remains authoritative.
            if args.first().is_some_and(|arg| arg == "guard")
                && let Some(value) = env.get("PACER_INTERNAL_NATIVE_BOOTSTRAP")
            {
                child.insert("PACER_INTERNAL_NATIVE_BOOTSTRAP".into(), value.clone());
            }
            let env = child;
            // Only the exact transport forms run natively; usage, help and errors stay the core's.
            let words: Vec<&str> = args.iter().map(String::as_str).collect();
            if words == ["api", "--stdio"] {
                pacer_server::run_stdio_blocking(Some(core), env)
            } else if matches!(words.as_slice(), ["serve"] | ["serve", "--port", _]) {
                let value = args
                    .get(2)
                    .cloned()
                    .or_else(|| env.get("PACER_PORT").cloned())
                    .unwrap_or_else(|| "4317".into());
                match value.parse::<u16>() {
                    Ok(port) => {
                        let mut service_argv = vec![exe.to_string_lossy().into_owned()];
                        service_argv.extend_from_slice(args);
                        pacer_server::run_serve_blocking(
                            Some(core),
                            env,
                            port,
                            version,
                            service_argv,
                        )
                    }
                    Err(_) => {
                        eprintln!("pacer: invalid serve port: {value}");
                        2
                    }
                }
            } else {
                exec_core(&core, args, &env)
            }
        }
        Err(error) => {
            eprintln!("pacer: {error}");
            if matches!(error, CoreMissing::InvalidArgv) {
                2
            } else {
                1
            }
        }
    }
}

/// Installation policy shares the API caller's role/grant/task-worktree detection.
fn run_install(
    args: &[String],
    env: &HashMap<String, String>,
    exe: &std::path::Path,
) -> Option<i32> {
    if !args.first().is_some_and(|verb| {
        matches!(
            verb.as_str(),
            "update" | "service" | "_service-reload" | "uninstall"
        )
    }) {
        return None;
    }
    let cli_env = CliEnv::from_vars(env.clone());
    let cwd = match std::env::current_dir() {
        Ok(cwd) => cwd,
        Err(error) => {
            eprintln!("pacer: could not read working directory: {error}");
            return Some(1);
        }
    };
    let executor = crate::caller_policy::executor_session_by_role(&cli_env, &cwd);
    pacer_install::cli::run(args, env, exe, executor)
}

/// `PACER_CORE=off`: the verbs the Rust build answers itself, and exit 69 for the rest. No
/// `pacer-core` is looked for, repaired, resolved or started on this path.
fn run_core_off(
    args: &[String],
    env: &HashMap<String, String>,
    exe: &std::path::Path,
    version: &str,
) -> i32 {
    if let [msg, hook, stop, flag, planner] = args
        && msg == "msg"
        && hook == "hook"
        && stop == "stop"
        && flag == "--planner"
        && ["claude-code", "codex"].contains(&planner.as_str())
    {
        use std::io::Read;
        let mut input = String::new();
        let _ = std::io::stdin()
            .take(1024 * 1024)
            .read_to_string(&mut input);
        let output = pacer_server::messaging_hook::stop(planner, &input);
        if !output.is_empty() {
            println!("{output}");
        }
        return 0;
    }
    let env = child_env(env, exe);
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    if words == ["api", "--stdio"] {
        eprintln!("pacer: PACER_CORE=off, no TypeScript core");
        pacer_server::run_stdio_blocking(None, env)
    } else if matches!(words.as_slice(), ["serve"] | ["serve", "--port", _]) {
        let value = args
            .get(2)
            .cloned()
            .or_else(|| env.get("PACER_PORT").cloned())
            .unwrap_or_else(|| "4317".into());
        let Ok(port) = value.parse::<u16>() else {
            eprintln!("pacer: invalid serve port: {value}");
            return 2;
        };
        eprintln!("pacer: PACER_CORE=off, no TypeScript core");
        let mut service_argv = vec![exe.to_string_lossy().into_owned()];
        service_argv.extend_from_slice(args);
        pacer_server::run_serve_blocking(None, env, port, version, service_argv)
    } else if words.first() == Some(&"doctor") {
        pacer_planner_host::cli::register_doctor();
        pacer_doctor::cli::run(&args[1..], &env)
    } else {
        let verb = words.first().copied().unwrap_or("(no command)");
        eprintln!("pacer: `{verb}` is not available in this build yet (PACER_CORE=off)");
        69
    }
}

fn is_non_empty(env: &HashMap<String, String>, key: &str) -> bool {
    env.get(key).is_some_and(|v| !v.is_empty())
}

fn is_session_attempt_plumbing(cmd: &str, rest: &[String], env: &HashMap<String, String>) -> bool {
    if cmd == "_session" {
        return rest.len() == 1
            && std::path::Path::new(&rest[0]).is_absolute()
            && env
                .get("PACER_ADMISSION_DIR")
                .is_some_and(|d| d == &rest[0])
            && is_non_empty(env, "PACER_ADMISSION_SESSION");
    }
    cmd == "_session-hook"
        && is_non_empty(env, "PACER_RUN_DIR")
        && is_non_empty(env, "PACER_REPORT_TOKEN")
}

fn dispatch_session(
    cmd: &str,
    rest: &[String],
    env: &HashMap<String, String>,
    version: &str,
) -> i32 {
    let orchestrator = env.get("PACER_ROLE").is_some_and(|v| v == "orchestrator")
        || is_non_empty(env, "PACER_RUN_GRANT");
    let exempt = is_session_attempt_plumbing(cmd, rest, env);
    if is_non_empty(env, "PACER_WORK_GRANT") && !exempt {
        eprintln!("pacer: work grants only allow scoped dispatch commands");
        return 2;
    }
    if is_non_empty(env, "PACER_ASSISTANT_GRANT") {
        eprintln!("pacer: an assistant grant only allows the MCP server");
        return 2;
    }
    if !exempt && orchestrator {
        eprintln!(
            "pacer: orchestrator role only allows review, stop, step result|skip|retry|artifact, run decide|choose|submit-graph|sync|publish, answer, question, ask --type ..."
        );
        return 2;
    }
    match cmd {
        "_session" => {
            if rest.len() != 1 {
                eprintln!("usage: pacer _session <run-dir>");
                return 2;
            }
            pacer_session_host::host::run_blocking(&rest[0], env.clone(), version)
        }
        "_session-hook" => {
            if rest.len() != 1 {
                eprintln!("usage: pacer _session-hook <run-dir>");
                return 2;
            }
            pacer_session_host::hook::run_blocking(&rest[0], env)
        }
        _ => 2,
    }
}

fn component_descriptor(version: &str) -> serde_json::Value {
    serde_json::json!({"schemaVersion": 1, "releaseVersion": version, "buildId": env!("PACER_COMPONENT_BUILD_ID"), "role": "front-door", "targetOs": env!("PACER_COMPONENT_TARGET_OS"), "targetArch": env!("PACER_COMPONENT_TARGET_ARCH")})
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod component_descriptor_tests {
    #[test]
    fn descriptor_has_independent_build_identity_and_no_hashes() {
        let value = super::component_descriptor("test-version");
        assert_eq!(value["role"], "front-door");
        assert_eq!(value["schemaVersion"], 1);
        assert_ne!(value["buildId"], "test-version");
        assert_eq!(value.as_object().unwrap().len(), 6);
        assert!(!value["targetOs"].as_str().unwrap().is_empty());
        assert!(!value["targetArch"].as_str().unwrap().is_empty());
    }
}
