//! Claude hook configuration: settings are parsed, never executed (`doctor-hooks.ts`).
use crate::{
    env::DoctorEnv,
    manifest,
    model::{Check, Evidence, Level, remedies},
    registry::DoctorCheck,
};
use pacer_agent_connect::{fsx::shell_command, jsonc::parse_jsonc};
use pacer_config::strategy::load_strategy;
use serde_json::{Map, Value};
use std::path::{Path, PathBuf};

pub struct HookChecks;

fn resolve(path: &str) -> PathBuf {
    let path = Path::new(path);
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir().unwrap_or_default().join(path)
    };
    let mut out = PathBuf::new();
    for part in abs.components() {
        match part {
            std::path::Component::ParentDir => {
                out.pop();
            }
            std::path::Component::CurDir => {}
            other => out.push(other),
        }
    }
    out
}

fn executable_present(env: &DoctorEnv, command: &str) -> bool {
    use std::os::unix::fs::PermissionsExt;
    if !command.contains('/') {
        return env.probes.which(command).is_some();
    }
    std::fs::metadata(command).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

fn group_has(
    settings: &Map<String, Value>,
    prefixes: &[(String, bool)],
    event: &str,
    suffix: &str,
    matcher: Option<&str>,
    missing: &mut bool,
) -> bool {
    let groups = settings
        .get("hooks")
        .and_then(|h| h.get(event))
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    groups.iter().any(|group| {
        let found = group.get("matcher");
        let matched = match matcher {
            Some(m) => found.and_then(Value::as_str) == Some(m),
            None => found.is_none_or(|m| matches!(m.as_str(), Some("" | "*"))),
        };
        matched
            && group
                .get("hooks")
                .and_then(Value::as_array)
                .is_some_and(|hooks| {
                    hooks.iter().any(|hook| {
                        hook.get("type").and_then(Value::as_str) == Some("command")
                            && hook.get("async") != Some(&Value::Bool(true))
                            && hook
                                .get("command")
                                .and_then(Value::as_str)
                                .is_some_and(|c| {
                                    prefixes.iter().any(|(prefix, available)| {
                                        if c != format!("{prefix} {suffix}") {
                                            return false;
                                        }
                                        if !available {
                                            *missing = true;
                                        }
                                        *available
                                    })
                                })
                    })
                })
    })
}

const GUARD_SCOPE: &str = "The delegation guard covers Agent and Task subagents, plus a Bash command that starts a known executor CLI (claude, codex, pi, opencode) with PACER_ROLE=executor or a pacer-managed CLAUDE_CONFIG_DIR/CODEX_HOME, including via env/exec, an export earlier in the same command, or bash -c/sh -c. It does not intercept normal direct edits or other shell commands, and it misses a variable exported in an earlier, separate Bash call, a launch hidden behind a script file, env/bash -c used with other flags, parenthesized/subshell grouping, or heredoc bodies (which can also false-positive, since they are not recognized as inert text); it runs an extra process on every Bash call. Executor sessions, PACER=off, another selected planner, relaxed mode, unknown planner usage, or no available executor can allow calls.";

impl DoctorCheck for HookChecks {
    fn id(&self) -> &'static str {
        "Claude hook configuration"
    }

    fn reads_agent_folders(&self) -> bool {
        true
    }

    fn run(&self, env: &DoctorEnv) -> Vec<Check> {
        let ctx = &env.ctx;
        let strategy = load_strategy(&ctx.pacer_home).ok();
        let records = manifest::read(ctx);
        let planner_agent = strategy
            .as_ref()
            .and_then(|s| s["planner"]["agent"].as_str());
        let applicable = planner_agent == Some("claude-code")
            || records.as_ref().is_ok_and(|r| {
                r.iter()
                    .any(|(_, rec)| rec.planner.starts_with("claude-code"))
            });
        if !applicable {
            return vec![];
        }
        let mut checks = hook_checks(env, strategy.as_ref(), records.as_ref().ok());
        checks.push(
            Check::info(
                "Claude handler probes",
                "UNVERIFIED: the isolated handler fixtures run in the TypeScript core and are not run natively yet",
            )
            .evidence(Evidence::Unverified),
        );
        checks
    }
}

fn hook_checks(
    env: &DoctorEnv,
    strategy: Option<&Value>,
    records: Option<&Vec<(String, pacer_agent_connect::record::PlannerRecord)>>,
) -> Vec<Check> {
    let ctx = &env.ctx;
    if let Some(strategy) = strategy
        && strategy["planner"]["agent"] != "claude-code"
    {
        return vec![
            Check::info(
                "Claude hook configuration",
                "UNVERIFIED: Claude Code is not selected as the planner. Installed Claude integrations were not inspected; default account settings were not used.",
            )
            .evidence(Evidence::Unverified)
            .fix("To inspect a Claude integration, select its Claude Code planner account and run diagnostics again."),
        ];
    }
    let account = strategy.and_then(|s| {
        s["accounts"]
            .get(s["planner"]["account"].as_str()?)
            .cloned()
    });
    let expected = account
        .as_ref()
        .and_then(|a| pacer_account_ops::account_folder(ctx, a));
    if let Some(account) = &account
        && account["source"] != "default"
        && expected.is_none()
    {
        let name = account["name"].as_str().unwrap_or("");
        return vec![
            Check::warn("Claude config folder", format!("Selected account {name} has no resolved configuration folder."))
                .evidence(Evidence::Unverified)
                .fix("Restore the selected account home or select an available planner account."),
            Check::warn("Claude hook configuration", "Selected account settings could not be inspected. Default account settings were not used.")
                .evidence(Evidence::Unverified),
            Check::info("Claude host invocation", "UNVERIFIED: selected account folder is unavailable; no host invocation evidence collected.")
                .evidence(Evidence::Unverified),
        ];
    }
    let folder = expected.unwrap_or_else(|| ctx.home.join(".claude"));
    let folder_text = folder.display().to_string();
    let override_dir = ctx.env.get("CLAUDE_CONFIG_DIR").filter(|v| !v.is_empty());
    let mismatch = override_dir.is_some_and(|o| resolve(o) != resolve(&folder_text));
    let mut prefixes = vec![("pacer".to_owned(), executable_present(env, "pacer"))];
    for (_, record) in records.map(|r| r.as_slice()).unwrap_or_default() {
        if record.planner.starts_with("claude-code") {
            let first = record.pacer_argv.first().map(String::as_str).unwrap_or("");
            prefixes.push((
                shell_command(&record.pacer_argv),
                executable_present(env, first),
            ));
        }
    }
    let mut checks = vec![{
        let mut c = Check::new(
            "Claude config folder",
            if mismatch { Level::Warn } else { Level::Info },
            format!(
                "Selected account settings: {folder_text}/settings.json{}. The Claude session may use different project or launch settings.",
                match override_dir {
                    Some(o) => format!("; service CLAUDE_CONFIG_DIR: {o}"),
                    None => "; service has no CLAUDE_CONFIG_DIR override".into(),
                }
            ),
        )
        .evidence(Evidence::Configured);
        if mismatch {
            c = c.fix("Launch Claude with the selected account folder, or select the matching planner account. Restart the service after changing its environment.");
        }
        c
    }];
    let (mut configured, mut message_hooks, mut missing) = (false, false, false);
    let mut issue =
        "Settings are missing. Reconnect Claude Code after reviewing the integration preview."
            .to_owned();
    if let Ok(text) = std::fs::read_to_string(folder.join("settings.json")) {
        match parse_jsonc(&text) {
            Ok(settings) => {
                let disabled = settings.get("disableAllHooks");
                let has = |event, suffix, matcher, missing: &mut bool| {
                    group_has(&settings, &prefixes, event, suffix, matcher, missing)
                };
                let session = has(
                    "SessionStart",
                    "status --hook claude-code",
                    None,
                    &mut missing,
                ) || has(
                    "SessionStart",
                    "msg hook session --planner claude-code",
                    None,
                    &mut missing,
                );
                let guard = has(
                    "PreToolUse",
                    "guard --planner claude-code",
                    Some("Agent|Task|Bash"),
                    &mut missing,
                );
                configured = disabled != Some(&Value::Bool(true)) && session && guard && !missing;
                message_hooks = disabled != Some(&Value::Bool(true))
                    && has(
                        "Stop",
                        "msg hook stop --planner claude-code",
                        None,
                        &mut missing,
                    )
                    && has(
                        "UserPromptSubmit",
                        "msg hook prompt --planner claude-code",
                        None,
                        &mut missing,
                    )
                    && !missing;
                issue = if missing {
                    "A registered hook command executable is missing or not executable. Reconnect the selected integration after restoring the command. No settings commands were executed."
                } else if disabled == Some(&Value::Bool(true)) {
                    "All Claude hooks are disabled in the selected account settings."
                } else if !session || !guard {
                    "Missing or unsupported session-start command or synchronous Agent|Task|Bash guard. Custom commands and matchers are not certified by this check."
                } else {
                    "Session-start context and synchronous Agent|Task|Bash guard are configured. Configuration is not evidence of live invocation."
                }
                .to_owned();
                if disabled.is_some_and(|d| !d.is_boolean()) {
                    configured = false;
                    issue = "The disableAllHooks setting has an invalid type.".into();
                }
            }
            Err(_) => {
                issue = "Settings JSON is malformed; repair it before reconnecting. No settings contents were executed.".into();
            }
        }
    }
    let agent = connectable_agent(ctx, strategy, records, &claude_target(strategy));
    let review = |check: Check| match &agent {
        Some(agent) => check.remedy(remedies::review(agent)),
        None => check,
    };
    let mut hook = Check::new(
        "Claude hook configuration",
        if configured && !mismatch {
            Level::Ok
        } else {
            Level::Warn
        },
        issue,
    )
    .evidence(if configured {
        Evidence::Configured
    } else {
        Evidence::Unverified
    });
    if !configured {
        hook = hook.fix("Review disabled hooks and settings in Claude. Preview and reconnect the selected Claude Code integration in Setup; preserve other hooks. Use pacer install claude-code only for the default account, or append #account for a named account.");
        hook = review(hook);
    }
    checks.push(hook);
    let mut messages = Check::new(
        "Claude message hooks",
        if message_hooks && !mismatch {
            Level::Ok
        } else {
            Level::Warn
        },
        if message_hooks {
            "Stop and UserPromptSubmit message hooks are configured."
        } else {
            "Stop or UserPromptSubmit message hook is missing or disabled."
        },
    )
    .evidence(if message_hooks {
        Evidence::Configured
    } else {
        Evidence::Unverified
    });
    if !message_hooks {
        messages =
            review(messages.fix("Reconnect the Claude Code integration to install message hooks."));
    }
    checks.push(messages);
    checks.push(Check::info("Claude guard scope", GUARD_SCOPE));
    checks.push(
        Check::info("Claude host invocation", "UNVERIFIED: no Claude host invocation evidence is collected. File integrity and fixture probes cannot prove Claude fired these hooks.")
            .evidence(Evidence::Unverified)
            .fix("In the intended Claude account, inspect /hooks and disabled hooks, project settings and launch overrides. Start a new session with debug logging and inspect SessionStart and PreToolUse Agent or Task invocation and output. Do not share credentials or full session logs."),
    );
    checks
}

/// The agent `agent.connect` would repair for this target (`connectableAgent`): the planner's
/// agent when it is the selected planner, the default target for any other agent.
pub(super) fn connectable_agent(
    ctx: &pacer_foundation::Ctx,
    strategy: Option<&Value>,
    _records: Option<&Vec<(String, pacer_agent_connect::record::PlannerRecord)>>,
    target: &str,
) -> Option<String> {
    let agent = manifest::recorded_agent(target)?;
    match strategy {
        Some(s) if s["planner"]["agent"] == agent => {
            let account = &s["accounts"][s["planner"]["account"].as_str()?];
            let key = super::strategy::planner_key(s)?;
            (target == key
                && (account["source"] == "default"
                    || pacer_account_ops::account_folder(ctx, account).is_some()))
            .then(|| agent.to_owned())
        }
        _ => (target == agent).then(|| agent.to_owned()),
    }
}

/// The manifest key of the Claude integration a repair addresses.
pub(super) fn claude_target(strategy: Option<&Value>) -> String {
    match strategy {
        Some(s) if s["planner"]["agent"] == "claude-code" => {
            super::strategy::planner_key(s).unwrap_or_else(|| "claude-code".into())
        }
        _ => "claude-code".into(),
    }
}
