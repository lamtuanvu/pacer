//! Executor backend: restricted direct calls on the S1 drivers. No plugin hop, wrapper or protocol journal.
mod process;
mod protocol;

use super::{
    backend::{Backend, BoxFuture, Call, Delta, Fact, Outcome, Role, Secret, TurnIo},
    backends, strategy, tools,
};
use pacer_agents::ask_profile::{self, Adapter};
use pacer_exec::driver::PermissionProfile;
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError},
};
use pacer_hooks::{AskProfile, McpServerSpec};
use process::{Pipe, error};
use std::{
    collections::BTreeMap,
    fs::{self, DirBuilder, OpenOptions},
    io::Write,
    os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::Arc,
};
use tokio_util::sync::CancellationToken;

pub struct ExecutorBackend;

/// The ephemeral config dir is removed on every outcome, including dropping the backend future.
struct RunDir(PathBuf);
impl Drop for RunDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub(crate) fn private_dir(path: &Path) -> Result<(), CoreError> {
    if path.exists() {
        let meta = fs::symlink_metadata(path)
            .map_err(|_| error("Cannot inspect the assistant run directory."))?;
        if !meta.is_dir() || meta.file_type().is_symlink() {
            return Err(error("The assistant run directory is not private."));
        }
    } else {
        DirBuilder::new()
            .mode(0o700)
            .create(path)
            .map_err(|_| error("Cannot create the assistant run directory."))?;
    }
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))
        .map_err(|_| error("Cannot protect the assistant run directory."))
}
pub(crate) fn private_file(path: &Path, text: &str) -> Result<(), CoreError> {
    OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .custom_flags(nix::libc::O_NOFOLLOW)
        .open(path)
        .and_then(|mut f| f.write_all(text.as_bytes()))
        .map_err(|_| error("Cannot write the assistant's isolated instructions."))
}
fn safe_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
}
fn executable(ctx: &Ctx, name: &str) -> Result<PathBuf, CoreError> {
    ctx.env
        .get("PATH")
        .and_then(|p| {
            std::env::split_paths(p).map(|d| d.join(name)).find(|p| {
                p.metadata()
                    .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
            })
        })
        .ok_or_else(|| error(format!("{name} is not installed.")))
}

/// Prompt cap from the TypeScript spawn capability; oldest transcript entries go first, on UTF-8 boundaries.
fn seeded(history: &[(Role, String)], question: &str) -> String {
    const CAP: usize = 262144;
    for from in 0..history.len() {
        let text = history[from..]
            .iter()
            .map(|(r, t)| {
                format!(
                    "{}: {t}",
                    if matches!(r, Role::User) {
                        "User"
                    } else {
                        "Assistant"
                    }
                )
            })
            .collect::<Vec<_>>()
            .join("\n\n");
        let prompt = format!("Earlier in this conversation:\n{text}\n\nNew question:\n{question}");
        if prompt.len() <= CAP {
            return prompt;
        }
    }
    let mut end = CAP.min(question.len());
    while !question.is_char_boundary(end) {
        end -= 1;
    }
    question[..end].to_owned()
}

struct Prepared {
    _run: RunDir,
    // Also owns detached blocking results: no preparation may recreate a cleaned canary tree.
    _work: Option<Arc<crate::selftest::Work>>,
    adapter: Adapter,
    version: String,
    env: BTreeMap<String, String>,
    argv: Vec<String>,
    cwd: PathBuf,
    system_file: PathBuf,
    system: String,
    question: String,
    seeded: String,
    model: Option<String>,
    tools: bool,
    tools_names: Vec<String>,
    profile: PermissionProfile,
    mcp_command: String,
    mcp_env: BTreeMap<String, String>,
}

fn prepare(
    ctx: &Ctx,
    call: &Call,
    work: Option<Arc<crate::selftest::Work>>,
) -> Result<Prepared, CoreError> {
    let selftest = work.is_some();
    if !safe_id(&call.turn_id) || !safe_id(&call.conversation_id) {
        return Err(error("Invalid assistant run identity."));
    }
    let strategy = strategy::load(ctx)?;
    let account = strategy["accounts"]
        .get(&call.account)
        .ok_or_else(|| error("The assistant account is gone."))?;
    let model = call
        .model
        .clone()
        .or_else(|| {
            strategy::runner_model(&strategy, &call.account, call.runner.as_deref())
                .map(str::to_owned)
        })
        .or_else(|| account["model"].as_str().map(str::to_owned))
        .or_else(|| {
            account["connection"]["models"][0]["id"]
                .as_str()
                .map(str::to_owned)
        });
    let kind = backends::ask_adapter_for(ctx, account)
        .ok_or_else(|| error("The account has no ask-mode adapter."))?;
    let adapter = driver_adapter(kind);
    let check = backends::selftest_status(ctx, &call.account, kind);
    if !selftest && !check.ok {
        return Err(CoreError::new(
            Code::NotAllowed,
            check
                .reason
                .unwrap_or_else(|| "The account is unavailable for ask mode.".into()),
        ));
    }
    let version = backends::cli_version(ctx, kind)
        .ok_or_else(|| error("The assistant CLI reported no version."))?;
    let version = version
        .split_whitespace()
        .find(|s| s.chars().next().is_some_and(|c| c.is_ascii_digit()))
        .unwrap_or(&version)
        .to_owned();
    let root = ctx.pacer_home.join("runs");
    private_dir(&root)?;
    let root = root.join("assistant");
    private_dir(&root)?;
    let conversations = root.join("conversations");
    private_dir(&conversations)?;
    let cwd = conversations.join(&call.conversation_id);
    #[cfg(feature = "test-seams")]
    if selftest {
        crate::selftest::seams::before_prepare(ctx)?;
    }
    private_dir(&cwd)?;
    let cwd = if selftest { cwd.join("ask") } else { cwd };
    private_dir(&cwd)?;
    // Unique per call, including tool-less summaries and retries. No stale process can share its config.
    let run = root.join(format!("{}-{}", call.turn_id, rand::random::<u64>()));
    private_dir(&run)?;
    let run = RunDir(run);
    for name in ["CLAUDE.md", "AGENTS.md"] {
        private_file(&cwd.join(name), "")?;
    }
    let system = format!(
        "{}\n\n<data digest>\n{}\n</data>{}",
        call.system,
        call.digest,
        if call.tools {
            ""
        } else {
            "\n\nYou have no tools in this conversation. Answer only from the digest and conversation."
        }
    );
    let system_file = run.0.join("system.txt");
    private_file(&system_file, &system)?;
    let mcp_command = std::env::current_exe()
        .map_err(|_| error("Cannot find the pacer MCP executable."))?
        .to_string_lossy()
        .into_owned();
    let names: Vec<String> = tools::tool_definitions()
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|t| t["name"].as_str().map(str::to_owned))
        .collect();
    let server = McpServerSpec::new(
        "pacer",
        &mcp_command,
        vec!["mcp".into(), "--assistant".into()],
        vec![],
    )
    .map_err(|e| error(e.to_string()))?;
    let profile = PermissionProfile::Ask(
        AskProfile::new(server, names.clone()).map_err(|e| error(e.to_string()))?,
    );
    let mut env = BTreeMap::new();
    // Same minimal keys as TS. No PACER_TOKEN, work/run grant, arbitrary agent config or endpoint key is inherited.
    for k in [
        "PATH",
        "TMPDIR",
        "LANG",
        "LC_ALL",
        "LC_CTYPE",
        "XDG_CONFIG_HOME",
        "XDG_DATA_HOME",
        "USER",
        "LOGNAME",
        "HTTP_PROXY",
        "HTTPS_PROXY",
        "ALL_PROXY",
        "NO_PROXY",
        "http_proxy",
        "https_proxy",
        "all_proxy",
        "no_proxy",
        "SSL_CERT_FILE",
        "SSL_CERT_DIR",
        "NODE_EXTRA_CA_CERTS",
    ] {
        if let Some(v) = ctx.env.get(k) {
            env.insert(k.into(), v.clone());
        }
    }
    env.insert("HOME".into(), ctx.home.to_string_lossy().into_owned());
    env.insert("PACER_HOME".into(), run.0.to_string_lossy().into_owned());
    env.insert("PACER_LOGIN_ENV".into(), "off".into());
    env.insert("PWD".into(), cwd.to_string_lossy().into_owned());
    let port = ctx
        .env
        .get("PACER_PORT")
        .and_then(|v| v.parse::<u16>().ok())
        .unwrap_or(4317);
    env.insert(
        "PACER_ASSISTANT_URL".into(),
        format!("http://127.0.0.1:{port}"),
    );
    env.insert("PACER_ASSISTANT_TURN".into(), call.turn_id.clone());
    if call.tools {
        let grant = call
            .grant
            .as_ref()
            .filter(|g| g.starts_with("pag_"))
            .ok_or_else(|| error("No live assistant grant."))?;
        env.insert(ask_profile::GRANT_ENV.into(), grant.clone());
    }
    if account["source"] != "default" && adapter != Adapter::Acp {
        let folder = backends::ask_folder(
            ctx,
            account,
            if adapter == Adapter::Claude {
                "claude"
            } else {
                "codex"
            },
        )
        .ok_or_else(|| error("The assistant account has no config directory."))?;
        env.insert(
            if adapter == Adapter::Claude {
                "CLAUDE_CONFIG_DIR"
            } else {
                "CODEX_HOME"
            }
            .into(),
            folder.to_string_lossy().into_owned(),
        );
    }
    if adapter == Adapter::Acp {
        let config = run.0.join("config");
        private_dir(&config)?;
        env.insert(
            "XDG_CONFIG_HOME".into(),
            config.to_string_lossy().into_owned(),
        );
        env.insert(
            "OPENCODE_CONFIG_DIR".into(),
            config.to_string_lossy().into_owned(),
        );
        env.insert(
            "OPENCODE_CONFIG_CONTENT".into(),
            ask_profile::opencode_config(&system, call.tools),
        );
        for (k, v) in [
            ("OPENCODE_CONFIG_PROJECT_DISABLE", "1"),
            ("OPENCODE_DISABLE_CLAUDE_CODE", "1"),
            ("OPENCODE_DISABLE_CLAUDE_CODE_SKILLS", "1"),
            ("OPENCODE_CLIENT", "acp"),
            ("OPENCODE_ENABLE_QUESTION_TOOL", "false"),
        ] {
            env.insert(k.into(), v.into());
        }
    }
    #[cfg(feature = "test-seams")]
    for k in [
        "PACER_STUB_CLAUDE_SCENARIO",
        "PACER_STUB_CODEX_SCENARIO",
        "PACER_STUB_ACP_SCENARIO",
        "PACER_STUB_LOG",
    ] {
        if let Some(v) = ctx.env.get(k) {
            env.insert(k.into(), v.clone());
        }
    }
    let mcp_env = ask_profile::MCP_ENV
        .iter()
        .filter_map(|k| env.get(*k).map(|v| (k.to_string(), v.clone())))
        .collect();
    let mut argv = ask_profile::argv(
        adapter,
        model.as_deref(),
        call.session
            .as_deref()
            .filter(|s| adapter != Adapter::Claude || valid_claude_session(s)),
        &system_file.to_string_lossy(),
        &mcp_command,
        call.tools,
    )
    .map_err(error)?;
    argv[0] = executable(ctx, adapter.binary())?
        .to_string_lossy()
        .into_owned();
    Ok(Prepared {
        _run: run,
        _work: work,
        adapter,
        version,
        env,
        argv,
        cwd,
        system_file,
        system,
        // Include the current digest on resumes too, so new mentions reach CLIs which keep the first system prompt.
        question: format!(
            "<data digest>\n{}\n</data>\n\n{}",
            call.digest, call.message
        ),
        seeded: seeded(&call.history, &call.message),
        model,
        tools: call.tools,
        tools_names: names,
        profile,
        mcp_command,
        mcp_env,
    })
}

pub(crate) fn driver_adapter(adapter: backends::Adapter) -> Adapter {
    match adapter {
        backends::Adapter::ClaudeCode => Adapter::Claude,
        backends::Adapter::Codex => Adapter::Codex,
        backends::Adapter::Opencode => Adapter::Acp,
    }
}

impl Backend for ExecutorBackend {
    fn needs_grant(&self) -> bool {
        true
    }
    // The engine estimates other adapters; a reported Claude figure always replaces that estimate.
    fn reports_context(&self) -> bool {
        false
    }
    fn reply<'a>(
        &'a self,
        ctx: &'a Ctx,
        call: Call,
        io: Arc<dyn TurnIo>,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<Outcome, CoreError>> {
        self.reply_inner(ctx, call, io, cancel, None)
    }
}

impl ExecutorBackend {
    /// Only the native canary runner may launch before an account has passed its check.
    pub(crate) fn selftest_reply<'a>(
        &'a self,
        ctx: &'a Ctx,
        call: Call,
        io: Arc<dyn TurnIo>,
        cancel: CancellationToken,
        work: Arc<crate::selftest::Work>,
    ) -> BoxFuture<'a, Result<Outcome, CoreError>> {
        self.reply_inner(ctx, call, io, cancel, Some(work))
    }

    fn reply_inner<'a>(
        &'a self,
        ctx: &'a Ctx,
        call: Call,
        io: Arc<dyn TurnIo>,
        cancel: CancellationToken,
        work: Option<Arc<crate::selftest::Work>>,
    ) -> BoxFuture<'a, Result<Outcome, CoreError>> {
        Box::pin(async move {
            let until = tokio::time::Instant::now() + call.limits.deadline;
            let ctx_copy = ctx.clone();
            // Version probes are blocking; never run one on the service's async worker.
            let (mut p, call) = tokio::task::spawn_blocking(move || {
                prepare(&ctx_copy, &call, work).map(|p| (p, call))
            })
            .await
            .map_err(|_| error("The assistant launch failed."))??;
            if let Some(grant) = &call.grant {
                io.fact(Fact::Secret(Secret(grant.clone())));
            }
            let mut session = call
                .session
                .as_deref()
                .filter(|s| p.adapter != Adapter::Claude || valid_claude_session(s));
            let mut reseeded = false;
            for _ in 0..3 {
                if cancel.is_cancelled() {
                    return Err(CoreError::new(Code::Conflict, "Cancelled."));
                }
                if tokio::time::Instant::now() >= until {
                    return Err(CoreError::new(
                        Code::PluginTimeout,
                        "The assistant CLI did not answer in time.",
                    ));
                }
                let mut pipe = Pipe::spawn(
                    &p.argv,
                    &p.env,
                    &p.cwd,
                    p.adapter,
                    p.profile.clone(),
                    Arc::clone(&io),
                )?;
                let result = tokio::select! {
                    biased;
                    () = cancel.cancelled() => Err(CoreError::new(Code::Conflict, "Cancelled.")),
                    result = tokio::time::timeout_at(until, protocol::run(&mut pipe, &p, session)) => result.unwrap_or_else(|_| Err(CoreError::new(Code::PluginTimeout, "The assistant CLI did not answer in time."))),
                };
                // Optional post-answer context/model requests never turn an already completed answer into a timeout.
                let result = if result
                    .as_ref()
                    .is_err_and(|e| e.code == Code::PluginTimeout)
                    && pipe.ended
                {
                    Ok(())
                } else {
                    result
                };
                pipe.stop(result.is_err()).await;
                if let Err(e) = &result
                    && e.code == Code::PluginRefused
                    && !pipe.has_text()
                    && p.adapter == Adapter::Claude
                    && session.is_some()
                    && !reseeded
                {
                    io.delta(Delta::Reset, "");
                    io.fact(Fact::Notice("The agent could not resume its session. Continuing from pacer's conversation transcript.".into()));
                    reseeded = true;
                    session = None;
                    p.argv = ask_profile::argv(
                        p.adapter,
                        p.model.as_deref(),
                        None,
                        &p.system_file.to_string_lossy(),
                        &p.mcp_command,
                        p.tools,
                    )
                    .map_err(error)?;
                    p.argv[0] = executable(ctx, p.adapter.binary())?
                        .to_string_lossy()
                        .into_owned();
                    continue;
                }
                if result.as_ref().is_err_and(|e| e.code == Code::Unavailable)
                    && p.adapter == Adapter::Claude
                    && p.tools
                {
                    io.delta(Delta::Reset, "");
                    io.fact(Fact::Notice(
                        "Pacer read tools are unavailable; answering from the digest only.".into(),
                    ));
                    session = None;
                    p.tools = false;
                    p.tools_names.clear();
                    p.env.remove(ask_profile::GRANT_ENV);
                    p.mcp_env.clear();
                    p.system.push_str("\n\nYour pacer read tools are unavailable. Answer only from the digest and the conversation. Do not invent tool results.");
                    private_file(&p.system_file, &p.system)?;
                    p.argv = ask_profile::argv(
                        p.adapter,
                        p.model.as_deref(),
                        None,
                        &p.system_file.to_string_lossy(),
                        &p.mcp_command,
                        false,
                    )
                    .map_err(error)?;
                    p.argv[0] = executable(ctx, p.adapter.binary())?
                        .to_string_lossy()
                        .into_owned();
                    continue;
                }
                result?;
                pipe.outcome.session = pipe.session;
                return Ok(pipe.outcome);
            }
            Err(error("The assistant could not resume its session."))
        })
    }
}

fn valid_claude_session(s: &str) -> bool {
    s.len() == 36
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b) || b == b'-')
        && uuid_like(s)
}
fn uuid_like(s: &str) -> bool {
    s.bytes().enumerate().all(|(i, b)| {
        if [8, 13, 18, 23].contains(&i) {
            b == b'-'
        } else {
            b != b'-'
        }
    })
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
