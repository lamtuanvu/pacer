//! The argument vectors of an interactive agent: `prepare` of the agent-session plugin
//! (`plugins/agent-session/index.ts`) for a conversation, and `launchFor` with
//! `session: "interactive"` (`src/exec/launch.ts`) for a reporting run. Arguments are data,
//! never a shell program; a long prompt goes into a private file and only its path is passed.
use pacer_foundation::fsutil::write_private;
use serde_json::json;
use std::path::Path;

/// Longer conversation requests go into `prompt.md` of the run directory.
const REQUEST_BYTES: usize = 32 * 1024;
/// `INTERACTIVE_PROMPT_BYTES`: the argv budget of a reporting run's prompt.
const PROMPT_BYTES: usize = 4096 - 512;

/// The agent to start.
pub struct Program<'a> {
    pub agent: &'a str,
    /// The resolved executable.
    pub path: &'a str,
    pub model: Option<&'a str>,
}

/// The native session a conversation runs in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Session {
    /// A new one, with the id it was given when the agent takes one.
    New(Option<String>),
    Resume(String),
}

impl Session {
    pub fn id(&self) -> Option<&str> {
        match self {
            Self::New(id) => id.as_deref(),
            Self::Resume(id) => Some(id),
        }
    }
}

fn text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn push(argv: &mut Vec<String>, args: &[&str]) {
    argv.extend(args.iter().map(|a| (*a).to_owned()));
}

/// The request as the agent gets it: itself, or a pointer to the file it was written to.
pub fn request(dir: &Path, text: &str) -> std::io::Result<String> {
    if text.len() <= REQUEST_BYTES {
        return Ok(text.to_owned());
    }
    let file = dir.join("prompt.md");
    write_private(&file, text.as_bytes())?;
    Ok(format!(
        "Read the request in {} and continue this conversation.",
        json!(file)
    ))
}

/// A conversation in `workspace`. `no_daemon` says the Codex CLI has that option: a shared daemon
/// would keep the environment, and so the account, of whoever started it.
pub fn conversation(
    p: &Program<'_>,
    session: &Session,
    request: &str,
    workspace: &Path,
    dir: &Path,
    no_daemon: bool,
) -> Result<Vec<String>, String> {
    let mut argv = vec![p.path.to_owned()];
    let (workspace, dir) = (text(workspace), text(dir));
    match p.agent {
        "codex" => {
            if matches!(session, Session::Resume(_)) {
                push(&mut argv, &["resume"]);
            }
            if no_daemon {
                push(&mut argv, &["--no-daemon"]);
            }
            push(
                &mut argv,
                &["-C", &workspace, "-s", "workspace-write", "--add-dir", &dir],
            );
            if let Some(model) = p.model {
                push(&mut argv, &["-m", model]);
            }
            let last = match session {
                Session::Resume(id) => id,
                Session::New(_) => request,
            };
            push(&mut argv, &["--", last]);
        }
        "claude-code" => {
            push(&mut argv, &["--add-dir", &dir]);
            if let Some(model) = p.model {
                push(&mut argv, &["--model", model]);
            }
            match session {
                Session::Resume(id) => push(&mut argv, &["--resume", id]),
                Session::New(id) => {
                    if let Some(id) = id {
                        push(&mut argv, &["--session-id", id]);
                    }
                    push(&mut argv, &["--", request]);
                }
            }
        }
        "opencode" => {
            push(&mut argv, &["--standalone"]);
            if let Some(id) = session.id() {
                push(&mut argv, &["--session", id]);
            }
            if matches!(session, Session::New(_)) {
                push(&mut argv, &["--prompt", request]);
            }
        }
        other => {
            return Err(format!(
                "Interactive sessions are not implemented for {other}."
            ));
        }
    }
    Ok(argv)
}

/// CLI dotted overrides split on every dot, including quoted paths; a TOML table value does not.
fn codex_trust(repo: &str, root: &str) -> String {
    let entry = |path: &str| format!("{}={{trust_level=\"trusted\"}}", json!(path));
    let mut entries = vec![entry(repo)];
    if root != repo {
        entries.push(entry(root));
    }
    format!("projects={{{}}}", entries.join(","))
}

/// `interactive pacer session` instructions: how a reporting run ends and asks.
pub fn report_instructions(task_id: &str) -> String {
    format!(
        "\n\nInteractive pacer session: completion requires running pacer report --task {task_id} --outcome done --summary \"<result>\" (or --outcome failed). Run pacer report with the launch environment unchanged; do not override PACER_HOME or HOME for it. Before asking the user, run pacer report --status needs-input --summary \"<question>\"; when resuming use --status running. Do not infer completion from the terminal. PACER_RUN_DIR identifies this attempt. You may write a longer Markdown result to $PACER_TRANSCRIPT_REPORT.\n"
    )
}

/// A reporting run of `prompt` (which already carries [`report_instructions`]). It works
/// unattended, so the agent's own permission prompts are off, as for a headless run.
pub fn reporting(
    p: &Program<'_>,
    prompt: &str,
    workspace: &Path,
    trust_root: &Path,
    dir: &Path,
) -> Result<Vec<String>, String> {
    let mut argv = vec![p.path.to_owned()];
    let (cwd, run) = (text(workspace), text(dir));
    // Grok always reads its brief from the private file.
    let prompt = if p.agent == "grok" || prompt.len() > PROMPT_BYTES {
        let file = dir.join("prompt.md");
        write_private(&file, prompt.as_bytes()).map_err(|e| e.to_string())?;
        format!(
            "Read the complete task instructions in {} and carry them out.",
            json!(file)
        )
    } else {
        prompt.to_owned()
    };
    let model = |argv: &mut Vec<String>, flag: &str| {
        if let Some(model) = p.model {
            push(argv, &[flag, model]);
        }
    };
    match p.agent {
        "codex" => {
            let trust = codex_trust(&cwd, &text(trust_root));
            push(
                &mut argv,
                &[
                    "--no-daemon",
                    "-c",
                    &trust,
                    "-C",
                    &cwd,
                    "--dangerously-bypass-approvals-and-sandbox",
                    "--add-dir",
                    &run,
                ],
            );
            model(&mut argv, "-m");
            push(&mut argv, &["--", &prompt]);
        }
        "claude-code" => {
            push(&mut argv, &["--dangerously-skip-permissions"]);
            model(&mut argv, "--model");
            push(&mut argv, &["--", &prompt]);
        }
        "cursor" => {
            push(
                &mut argv,
                &[
                    "--force",
                    "--trust",
                    "--sandbox",
                    "disabled",
                    "--workspace",
                    &cwd,
                ],
            );
            model(&mut argv, "--model");
            push(&mut argv, &["--", &prompt]);
        }
        "grok" => {
            push(&mut argv, &["--cwd", &cwd, "--always-approve"]);
            model(&mut argv, "--model");
            push(&mut argv, &["--", &prompt]);
        }
        "agy" => {
            push(
                &mut argv,
                &["--dangerously-skip-permissions", "--add-dir", &cwd],
            );
            model(&mut argv, "--model");
            push(&mut argv, &["--prompt-interactive", &prompt]);
        }
        // Its model is in OPENCODE_CONFIG_CONTENT: the full TUI takes neither --agent nor -m.
        "opencode" => push(&mut argv, &["--standalone", "--auto", "--prompt", &prompt]),
        other => return Err(format!("no interactive launcher for provider \"{other}\"")),
    }
    Ok(argv)
}

#[cfg(test)]
mod tests;
