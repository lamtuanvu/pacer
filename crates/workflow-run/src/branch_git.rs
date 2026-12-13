//! Bounded argv-only git children with the TypeScript git environment allowlist.
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError},
};
use pacer_workflow::defs::internal;
use std::{
    io::Read,
    os::unix::process::CommandExt,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

pub struct Output {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}
pub fn clean(raw: &str) -> String {
    let line = raw.trim().lines().next().unwrap_or("");
    match regex::Regex::new(r"/(?:Users|Volumes|home|tmp)/[^\s:]+") {
        Ok(re) => re.replace_all(line, "<path>").into_owned(),
        Err(_) => "git failed".into(),
    }
}
fn allowed(k: &str) -> bool {
    if k.starts_with("PACER_") || matches!(k, "GIT_DIR" | "GIT_WORK_TREE" | "GIT_INDEX_FILE") {
        return false;
    }
    k.starts_with("GIT_")
        || k.starts_with("GH_")
        || k.starts_with("GCM_")
        || k.starts_with("SSH_")
        || k.ends_with("_CA_BUNDLE")
        || matches!(
            k,
            "PATH"
                | "HOME"
                | "ALL_PROXY"
                | "NODE_EXTRA_CA_CERTS"
                | "http_proxy"
                | "https_proxy"
                | "HTTP_PROXY"
                | "HTTPS_PROXY"
                | "no_proxy"
                | "NO_PROXY"
                | "LANG"
                | "LC_ALL"
        )
}
fn drain(mut stream: impl Read + Send + 'static) -> std::thread::JoinHandle<String> {
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = stream.read_to_end(&mut bytes);
        String::from_utf8_lossy(&bytes).into_owned()
    })
}
pub fn run(ctx: &Ctx, top: &str, args: &[&str], timeout: Duration) -> Result<Output, CoreError> {
    let mut cmd = Command::new("git");
    cmd.arg("-C")
        .arg(top)
        .args(args)
        .env_clear()
        .envs(ctx.env.iter().filter(|(k, _)| allowed(k)))
        .env("HOME", &ctx.home)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_ASKPASS", "true")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0);
    let mut child = cmd
        .spawn()
        .map_err(|e| CoreError::new(Code::Unavailable, e.to_string()))?;
    let stdout = child.stdout.take().map(drain);
    let stderr = child.stderr.take().map(drain);
    let start = Instant::now();
    let code = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status.code().unwrap_or(137),
            Ok(None) if start.elapsed() < timeout => std::thread::sleep(Duration::from_millis(5)),
            _ => {
                if let Ok(pid) = i32::try_from(child.id()) {
                    let _ = nix::sys::signal::killpg(
                        nix::unistd::Pid::from_raw(pid),
                        nix::sys::signal::Signal::SIGKILL,
                    );
                }
                let _ = child.kill();
                let _ = child.wait();
                break 137;
            }
        }
    };
    let text = |handle: Option<std::thread::JoinHandle<String>>| -> Result<String, CoreError> {
        handle
            .map(|h| h.join().map_err(|_| internal("git output reader failed")))
            .transpose()
            .map(|s| s.unwrap_or_default())
    };
    Ok(Output {
        code,
        stdout: text(stdout)?,
        stderr: text(stderr)?,
    })
}
