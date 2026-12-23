//! What the installed CLI can do and the native session it runs in: `probeAgentSession`
//! (`src/session/agent-probe.ts`), `capabilities` and `identity` of the agent-session plugin,
//! `conversationIdentity` and `codexInteractiveGap`. A CLI's output may hold account data, so no
//! refusal repeats it.
use crate::args::{Program, Session};
use pacer_exec::login_env::Env;
use serde_json::{Value, json};
use std::{
    io::Read,
    path::Path,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

const PROBE: Duration = Duration::from_secs(5);
const IDENTITY: Duration = Duration::from_secs(15);
const OUTPUT_CAP: u64 = 1 << 20;

/// Runs a short CLI call and returns its output, or `None` when it failed, printed too much or
/// took too long (it is killed then).
fn capture(argv: &[&str], cwd: &Path, env: &Env, wait: Duration) -> Option<String> {
    let mut child = Command::new(argv.first()?)
        .args(&argv[1..])
        .current_dir(cwd)
        .env_clear()
        .envs(env)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .ok()?;
    let mut out = child.stdout.take()?;
    let (send, receive) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = (&mut out).take(OUTPUT_CAP + 1).read_to_end(&mut bytes);
        let _ = send.send(bytes);
    });
    let until = Instant::now() + wait;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < until => std::thread::sleep(Duration::from_millis(20)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    };
    // A descendant that keeps the pipe open does not hold the launch.
    let bytes = receive.recv_timeout(Duration::from_secs(1)).ok()?;
    (status.success() && bytes.len() as u64 <= OUTPUT_CAP)
        .then(|| String::from_utf8_lossy(&bytes).into_owned())
}

/// An option token of a help text, not a substring such as `--model-provider`.
fn has_option(help: &str, option: &str) -> bool {
    help.split(|c: char| c.is_whitespace() || matches!(c, ',' | '[' | ']' | '=' | '<'))
        .any(|word| word == option)
}

fn missing(help: &str, options: &[&str]) -> Option<String> {
    let missing: Vec<&str> = options
        .iter()
        .copied()
        .filter(|o| !has_option(help, o))
        .collect();
    (!missing.is_empty()).then(|| missing.join(", "))
}

/// What a conversation launch needs to know about the CLI.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Probe {
    /// Codex: the CLI takes `--no-daemon`.
    pub no_daemon: bool,
}

/// Checks that the CLI can run a conversation in this environment.
pub fn probe(p: &Program<'_>, resume: bool, cwd: &Path, env: &Env) -> Result<Probe, String> {
    let agent = p.agent;
    let required: &[&str] = match agent {
        "codex" => &[
            "--config",
            "--cd",
            "--sandbox",
            "--add-dir",
            "--model",
            "--image",
            "--dangerously-bypass-hook-trust",
        ],
        "claude-code" => &[
            "--session-id",
            "--resume",
            "--add-dir",
            "--model",
            "--settings",
        ],
        "opencode" => &["--standalone", "--session", "--prompt"],
        _ => {
            return Err(format!(
                "Interactive sessions are not implemented for {agent}."
            ));
        }
    };
    let run = |args: &[&str]| {
        let mut argv = vec![p.path];
        argv.extend(args);
        capture(&argv, cwd, env, PROBE)
            .filter(|out| !out.trim().is_empty())
            .ok_or_else(|| {
                format!(
                    "{agent}: {} probe failed. Check that it is installed and runs in this account's environment.",
                    args.join(" ")
                )
            })
    };
    run(&["--version"])?;
    let help = run(&["--help"])?;
    if let Some(options) = missing(&help, required) {
        return Err(format!(
            "{agent} is missing interactive CLI options: {options}. Update this CLI or choose another executor."
        ));
    }
    match agent {
        "codex" => {
            let resume_help = run(&["resume", "--help"])?;
            if let Some(options) =
                missing(&resume_help, &["--cd", "--sandbox", "--add-dir", "--model"])
            {
                return Err(format!("codex resume is missing CLI options: {options}."));
            }
            let used = if resume { &resume_help } else { &help };
            Ok(Probe {
                no_daemon: has_option(used, "--no-daemon"),
            })
        }
        "opencode" => {
            if !has_option(&run(&["api", "--help"])?, "--standalone") {
                return Err("OpenCode needs a standalone API command to create and recover native sessions. Update this CLI.".into());
            }
            Ok(Probe::default())
        }
        _ => Ok(Probe::default()),
    }
}

/// `conversationIdentity`: the native session of a conversation, never the most recent history.
/// `saved` is the session to continue.
pub fn identity(
    p: &Program<'_>,
    saved: Option<&str>,
    task_id: &str,
    cwd: &Path,
    env: &Env,
) -> Result<Session, String> {
    if p.agent != "opencode" {
        return Ok(match saved {
            Some(id) => Session::Resume(id.to_owned()),
            None => {
                Session::New((p.agent == "claude-code").then(|| uuid::Uuid::new_v4().to_string()))
            }
        });
    }
    let argument = match saved {
        Some(id) => format!("sessionID={id}"),
        None => {
            let mut data = json!({"title": format!("pacer {task_id}"), "agent": "build"});
            if let Some(model) = p.model {
                let (provider, id) = model
                    .split_once('/')
                    .filter(|(p, m)| !p.is_empty() && !m.is_empty())
                    .ok_or("OpenCode models must use provider/model format.")?;
                data["model"] = json!({"providerID": provider, "id": id});
            }
            data.to_string()
        }
    };
    let (call, flag) = match saved {
        Some(_) => ("session.get", "--param"),
        None => ("session.create", "--data"),
    };
    let argv = [p.path, "api", "--standalone", call, flag, &argument];
    let id = capture(&argv, cwd, env, IDENTITY)
        .and_then(|out| serde_json::from_str::<Value>(&out).ok())
        .and_then(|reply| reply["data"]["id"].as_str().map(str::to_owned))
        .filter(|id| pacer_sessions::params::valid_session_id(id));
    match (id, saved) {
        (Some(id), None) => Ok(Session::New(Some(id))),
        (Some(id), Some(saved)) if id == saved => Ok(Session::Resume(id)),
        (_, Some(_)) => Err("opencode could not recover this native session. Check that its history still exists in the selected account.".into()),
        (_, None) => Err("opencode could not create a native session. Check this account's CLI configuration.".into()),
    }
}

/// `requireCodexInteractive`: a reporting run needs per-run hook overrides (codex-cli 0.162.1).
pub fn require_codex_hooks(path: &str, cwd: &Path, env: &Env) -> Result<(), String> {
    let refuse = |gap: String| {
        Err(format!(
            "Codex interactive mode requires per-run hook overrides (codex-cli >= 0.162.1): {gap}; upgrade this runner or explicitly configure session: headless"
        ))
    };
    let Some(out) = capture(&[path, "--version"], cwd, env, PROBE) else {
        return refuse("could not verify codex-cli version (codex --version failed)".into());
    };
    let found = out
        .trim()
        .strip_prefix("codex-cli ")
        .and_then(|rest| rest.split_whitespace().next())
        .and_then(|v| {
            let parts: Vec<u64> = v
                .split('.')
                .map(str::parse)
                .collect::<Result<_, _>>()
                .ok()?;
            <[u64; 3]>::try_from(parts).ok()
        });
    match found {
        Some(v) if v >= [0, 162, 1] => Ok(()),
        Some([a, b, c]) => refuse(format!(
            "codex-cli {a}.{b}.{c} is below 0.162.1 and has no per-run hook overrides"
        )),
        None => refuse("could not verify codex-cli version (unrecognized output)".into()),
    }
}

#[cfg(test)]
mod tests;
