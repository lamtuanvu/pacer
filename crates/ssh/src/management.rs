//! Host-management capability: fixed scripts in argv, values on stdin. The login shell sees
//! only a single-line ASCII bootstrap, safe for POSIX, fish and csh login shells (S2.10 N1).
use crate::{
    HostTarget, Op, RunResult, SshError, control,
    host::{MAX_OUTPUT, payload, served},
    ops::ssh_argv,
    proc::{self, Spec, StdinSource},
    scripts::Script,
    target::{new_nonce, shq},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use pacer_foundation::Ctx;
use std::time::Duration;

/// In-process capability. Callers can execute only validated fixed operations, never text.
pub trait HostRunner: Send + Sync {
    fn terminal_argv(&self, target: &HostTarget, builtin: bool) -> Vec<String> {
        if builtin {
            vec![
                "ssh".into(),
                "-o".into(),
                "BatchMode=yes".into(),
                "-o".into(),
                "ConnectTimeout=10".into(),
                "--".into(),
                target.ssh().into(),
            ]
        } else {
            vec!["ssh".into(), target.ssh().into()]
        }
    }
    fn run(&self, target: &HostTarget, op: &Op) -> Result<RunResult, SshError>;
}
#[derive(Clone)]
pub struct ManagementHost {
    ctx: Ctx,
}
impl ManagementHost {
    pub fn new(ctx: &Ctx) -> Self {
        Self { ctx: ctx.clone() }
    }
}
/// SSH argv plus the private argument frame. No user value occurs in any argv word.
pub fn request(
    target: &HostTarget,
    control_path: &str,
    op: &Op,
    nonce: Option<&str>,
) -> Result<(Vec<String>, Vec<u8>), SshError> {
    if !matches!(
        op,
        Op::Probe
            | Op::CheckRepo { .. }
            | Op::CheckHome { .. }
            | Op::Clone { .. }
            | Op::SetIdentity { .. }
            | Op::Clean { .. }
            | Op::CodexUsage { .. }
    ) {
        return Err(SshError::Invalid("not a host management operation".into()));
    }
    let args = op.args()?;
    if op.needs_nonce() != nonce.is_some() {
        return Err(SshError::Invalid("completion nonce".into()));
    }
    if nonce.is_some_and(|n| !crate::target::valid_nonce(n)) {
        return Err(SshError::Invalid("completion nonce".into()));
    }
    let mut program = String::from(
        "IFS= read -r pacer_args || exit 1; eval \"$(printf %s \"$pacer_args\" | base64 -d)\"; printf '__PACER_BEGIN__\\n'; ",
    );
    if let Some(nonce) = nonce {
        program.push_str(&format!("( {}\n); pacer_result=$?; printf '\\n__PACER_DONE__={nonce}\\n'; exit \"$pacer_result\"",op.script().text()));
    } else {
        program.push_str(op.script().text());
    }
    // Reuse the adapter's fixed option builder and target validation, replacing only its
    // command word with the login-shell-neutral bootstrap. Base64 encodes fixed code only.
    let mut argv = ssh_argv(target, control_path, Script::Probe, &[], None)?;
    let remote = format!(
        "bash -lc 'eval \"$(printf %s {} | base64 -d)\"' pacer",
        STANDARD.encode(program)
    );
    if let Some(last) = argv.last_mut() {
        *last = remote;
    }
    let assignments = format!(
        "set -- {}",
        args.iter().map(|a| shq(a)).collect::<Vec<_>>().join(" ")
    );
    Ok((
        argv,
        format!("{}\n", STANDARD.encode(assignments)).into_bytes(),
    ))
}
impl HostRunner for ManagementHost {
    fn run(&self, target: &HostTarget, op: &Op) -> Result<RunResult, SshError> {
        served(&self.ctx, op)?;
        let nonce = op.needs_nonce().then(new_nonce);
        let (argv, input) = request(
            target,
            &control::control_path(&self.ctx.pacer_home)?,
            op,
            nonce.as_deref(),
        )?;
        let mut spec = Spec::new(
            argv,
            Duration::from_secs(50),
            (MAX_OUTPUT + 4096 + 65_536) as u64,
        );
        spec.env = proc::filter_env(self.ctx.env.iter().map(|(k, v)| (k.into(), v.into())));
        spec.stdin = StdinSource::Bytes(input);
        let out = proc::run(spec)?;
        if out.code == Some(255) {
            return Err(SshError::ConnectionFailed);
        }
        if out.timed_out {
            return Err(SshError::Timeout);
        }
        if out.overflow {
            return Err(SshError::TooLarge("remote output".into()));
        }
        let body = payload(&out.stdout).ok_or(SshError::NoPayload)?;
        let (body, completed) = match nonce {
            Some(nonce) => {
                let suffix = format!("\n__PACER_DONE__={nonce}\n");
                match body.strip_suffix(suffix.as_bytes()) {
                    Some(body) => (body, true),
                    None => (body, false),
                }
            }
            None => (body, true),
        };
        if body.len() > MAX_OUTPUT {
            return Err(SshError::TooLarge("remote output".into()));
        }
        Ok(RunResult {
            code: out.code.unwrap_or(-1),
            stdout: String::from_utf8_lossy(body).into(),
            stderr: String::from_utf8_lossy(&out.stderr).into(),
            timed_out: false,
            completed,
        })
    }
}
