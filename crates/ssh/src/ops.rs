//! The remote operations and the ssh argv they become.
//!
//! An [`Op`] holds user values; [`Op::args`] checks each one against the shape its fixed script
//! expects (ports of the `*Argv` checks in `plugins/pacer-ssh/probe.ts`, stricter where noted)
//! and [`ssh_argv`] builds the argument vector. Nothing here starts a process.

use crate::{
    error::{Result, invalid},
    scripts::Script,
    target::{HostTarget, has_control, shq, valid_nonce, valid_target},
};

const MAX_ARG: usize = 4096;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Op {
    /// Tool and platform facts of the host.
    Probe,
    /// Read-only facts of a checkout.
    CheckRepo { path: String },
    /// Does an account home folder exist.
    CheckHome { path: String },
    /// `git clone -- url path`; the path must not exist.
    Clone { path: String, url: String },
    /// `git config --local user.name/user.email` in a checkout.
    SetIdentity {
        path: String,
        name: String,
        email: String,
    },
    /// Remove a task's remote worktree, run folder and branch.
    Clean {
        worktree: String,
        run_dir: String,
        checkout: String,
        task: String,
        delete_branch: String,
        force: bool,
    },
    /// The task question file of a remote worktree.
    Question { dir: String },
    /// Codex rate-limit lines from the host's rollout logs.
    CodexUsage { home: Option<String> },
    /// Is the content-addressed runtime present.
    BinaryCheck { hash: String },
    /// Store the runtime read as base64 from stdin.
    BinaryUpload { hash: String },
    /// `git bundle create - base..branch`.
    BundleOut {
        repo: String,
        base: String,
        branch: String,
    },
    /// The socket bridge to a run's session.
    SessionPipe { dir: String },
}

fn abs_path(value: &str) -> bool {
    value.starts_with('/') && value.len() <= MAX_ARG && !has_control(value)
}

fn abs_or_home(value: &str) -> bool {
    (value.starts_with('/') || value.starts_with("~/"))
        && value.len() <= MAX_ARG
        && !has_control(value)
}

fn lower_hex(value: &str, min: usize, max: usize) -> bool {
    (min..=max).contains(&value.len())
        && value
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}

fn digits(value: &str, len: usize) -> bool {
    value.len() == len && value.bytes().all(|c| c.is_ascii_digit())
}

/// `^t-\d{8}-\d{6}-[0-9a-f]{4}$`.
pub fn task_id(value: &str) -> bool {
    let mut parts = value.split('-');
    matches!(
        (parts.next(), parts.next(), parts.next(), parts.next(), parts.next()),
        (Some("t"), Some(d), Some(t), Some(h), None)
            if digits(d, 8) && digits(t, 6) && h.len() == 4 && lower_hex(h, 4, 4)
    )
}

/// `^[1-9][0-9]*$`.
fn positive(value: &str) -> bool {
    !value.is_empty() && !value.starts_with('0') && value.bytes().all(|c| c.is_ascii_digit())
}

/// `^pacer/[A-Za-z0-9._/-]+$` with no `..` or `//`.
pub fn pacer_branch(value: &str) -> bool {
    value.strip_prefix("pacer/").is_some_and(|rest| {
        !rest.is_empty()
            && rest
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"._/-".contains(&c))
            && !value.contains("..")
            && !value.contains("//")
    })
}

/// `^/.+/\.pacer-remote/runs/<task>/<attempt>$`.
fn run_dir(value: &str) -> bool {
    if !abs_path(value) {
        return false;
    }
    let Some((rest, attempt)) = value.rsplit_once('/') else {
        return false;
    };
    let Some((rest, task)) = rest.rsplit_once('/') else {
        return false;
    };
    let Some(front) = rest.strip_suffix("/.pacer-remote/runs") else {
        return false;
    };
    !front.is_empty() && positive(attempt) && task_id(task)
}

impl Op {
    pub fn script(&self) -> Script {
        match self {
            Op::Probe => Script::Probe,
            Op::CheckRepo { .. } | Op::CheckHome { .. } | Op::Clone { .. } => Script::CheckRepo,
            Op::SetIdentity { .. } => Script::SetIdentity,
            Op::Clean { .. } => Script::Clean,
            Op::Question { .. } => Script::Question,
            Op::CodexUsage { .. } => Script::CodexUsage,
            Op::BinaryCheck { .. } | Op::BinaryUpload { .. } => Script::Binary,
            Op::BundleOut { .. } => Script::BundleOut,
            Op::SessionPipe { .. } => Script::SessionPipe,
        }
    }

    /// Operations that change the remote end end with a completion marker, so a lost ssh
    /// status cannot pass for success.
    pub fn needs_nonce(&self) -> bool {
        matches!(
            self,
            Op::Clone { .. } | Op::SetIdentity { .. } | Op::Clean { .. } | Op::BinaryUpload { .. }
        )
    }

    /// The script arguments, each checked.
    pub fn args(&self) -> Result<Vec<String>> {
        match self {
            Op::Probe => Ok(vec![]),
            Op::CheckRepo { path } | Op::CheckHome { path } => {
                if path.is_empty() || path.len() > MAX_ARG || has_control(path) {
                    return invalid("remote path");
                }
                let mode = if matches!(self, Op::CheckHome { .. }) {
                    "home"
                } else {
                    "check"
                };
                Ok(vec![path.clone(), mode.into()])
            }
            Op::Clone { path, url } => {
                if !abs_or_home(path) {
                    return invalid("clone path");
                }
                // Only the https/ssh/scp forms pacer maps to a repo key: no `ext::` or other
                // transport helper can run a command on the host.
                if url.len() > MAX_ARG
                    || has_control(url)
                    || pacer_config::host::repo_key(url).is_none()
                {
                    return invalid("clone url");
                }
                Ok(vec![path.clone(), "clone".into(), url.clone()])
            }
            Op::SetIdentity { path, name, email } => {
                let field = |v: &String| !v.is_empty() && v.len() <= 256 && !has_control(v);
                if !abs_or_home(path) || !field(name) || !field(email) {
                    return invalid("identity");
                }
                Ok(vec![path.clone(), name.clone(), email.clone()])
            }
            Op::Clean {
                worktree,
                run_dir: dir,
                checkout,
                task,
                delete_branch,
                force,
            } => {
                let branch_ok = delete_branch.is_empty()
                    || *delete_branch == format!("pacer/{task}")
                    || delete_branch
                        .strip_prefix(&format!("pacer/{task}-"))
                        .is_some_and(positive);
                if !abs_path(worktree)
                    || !abs_path(dir)
                    || !abs_or_home(checkout)
                    || !task_id(task)
                    || !branch_ok
                {
                    return invalid("clean");
                }
                let mut args = vec![
                    worktree.clone(),
                    dir.clone(),
                    checkout.clone(),
                    task.clone(),
                    delete_branch.clone(),
                ];
                if *force {
                    args.push("force".into());
                }
                Ok(args)
            }
            Op::Question { dir } => {
                if !abs_path(dir) {
                    return invalid("question folder");
                }
                Ok(vec![dir.clone()])
            }
            Op::CodexUsage { home } => match home {
                None => Ok(vec![]),
                Some(home) if abs_or_home(home) => Ok(vec![home.clone()]),
                Some(_) => invalid("codex home"),
            },
            Op::BinaryCheck { hash } | Op::BinaryUpload { hash } => {
                if !lower_hex(hash, 64, 64) {
                    return invalid("binary hash");
                }
                let action = if matches!(self, Op::BinaryCheck { .. }) {
                    "check"
                } else {
                    "upload"
                };
                Ok(vec![hash.clone(), action.into()])
            }
            Op::BundleOut { repo, base, branch } => {
                if !abs_path(repo) || !lower_hex(base, 40, 64) || !pacer_branch(branch) {
                    return invalid("bundle tuple");
                }
                Ok(vec![repo.clone(), base.clone(), branch.clone()])
            }
            Op::SessionPipe { dir } => {
                if !run_dir(dir) {
                    return invalid("session folder");
                }
                Ok(vec![dir.clone()])
            }
        }
    }

    /// The complete argument vector, `ssh` first.
    pub fn argv(
        &self,
        target: &HostTarget,
        control_path: &str,
        nonce: Option<&str>,
    ) -> Result<Vec<String>> {
        if self.needs_nonce() != nonce.is_some() {
            return invalid("completion nonce");
        }
        ssh_argv(target, control_path, self.script(), &self.args()?, nonce)
    }
}

/// `^/[^\x00-\x1f]*/cm-%C$`, at most 512 bytes.
pub fn valid_control_path(value: &str) -> bool {
    value.len() <= 512
        && value.starts_with('/')
        && value.ends_with("/cm-%C")
        && value.chars().all(|c| (c as u32) >= 0x20)
}

/// The argument vector for one fixed script. The remote command is a single word that the
/// remote login shell reads: `bash -lc <quoted program> pacer <quoted args>`.
pub fn ssh_argv(
    target: &HostTarget,
    control_path: &str,
    script: Script,
    args: &[String],
    nonce: Option<&str>,
) -> Result<Vec<String>> {
    if !valid_target(target.ssh()) || !valid_control_path(control_path) {
        return invalid("ssh snapshot");
    }
    // A backslash or `!` is not safe inside single quotes for every login shell (fish treats
    // `\'` as an escape, tcsh expands `!`). Refused for every shell-bound value: a deliberate
    // deviation from the TypeScript (RUST-7).
    if args.iter().any(|a| a.contains(['\\', '!'])) {
        return invalid("a backslash or ! in a remote value");
    }
    let text = script.text();
    let program = match nonce {
        Some(nonce) if valid_nonce(nonce) => format!(
            "printf '__PACER_BEGIN__\\n'; ( {text}\n); pacer_result=$?; printf '\\n__PACER_DONE__={nonce}\\n'; exit \"$pacer_result\""
        ),
        Some(_) => return invalid("completion nonce"),
        None => format!("printf '__PACER_BEGIN__\\n'; {text}"),
    };
    let mut remote = format!("bash -lc {} pacer", shq(&program));
    for arg in args {
        remote.push(' ');
        remote.push_str(&shq(arg));
    }
    let mut argv: Vec<String> = [
        "ssh",
        "-o",
        "BatchMode=yes",
        "-o",
        "ConnectTimeout=10",
        "-o",
        "ServerAliveInterval=15",
        "-o",
        "ServerAliveCountMax=2",
        "-o",
        "ControlMaster=auto",
        "-o",
    ]
    .map(String::from)
    .into();
    argv.push(format!("ControlPath={control_path}"));
    argv.extend(["-o", "ControlPersist=60", "--"].map(String::from));
    argv.push(target.ssh().to_owned());
    argv.push(remote);
    Ok(argv)
}

/// `ssh -O stop`: the master stops accepting new multiplexing requests and removes its socket;
/// sessions already running on it continue and `ControlPersist` reaps it when idle. (`-O exit`
/// would kill every other session to the host.)
pub fn control_stop_argv(target: &HostTarget, control_path: &str) -> Result<Vec<String>> {
    if !valid_control_path(control_path) {
        return invalid("ssh snapshot");
    }
    let mut argv: Vec<String> = ["ssh", "-O", "stop", "-o", "BatchMode=yes", "-o"]
        .map(String::from)
        .into();
    argv.push(format!("ControlPath={control_path}"));
    argv.extend(["--".to_owned(), target.ssh().to_owned()]);
    Ok(argv)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;

    fn target() -> HostTarget {
        HostTarget::new("box", "dev@box.example").unwrap()
    }
    const CP: &str = "/tmp/x/cm-%C";

    #[test]
    fn probe_argv_has_the_fixed_options_and_one_remote_word() {
        let argv = Op::Probe.argv(&target(), CP, None).unwrap();
        assert_eq!(argv[0], "ssh");
        assert!(argv.windows(2).any(|w| w == ["-o", "BatchMode=yes"]));
        assert!(argv.windows(2).any(|w| w == ["-o", "ConnectTimeout=10"]));
        assert_eq!(argv[argv.len() - 3], "--");
        assert_eq!(argv[argv.len() - 2], "dev@box.example");
        assert!(argv[argv.len() - 1].starts_with("bash -lc "));
        assert!(argv.iter().all(|a| !a.contains('\0')));
    }

    #[test]
    fn user_values_are_quoted_not_interpolated() {
        let op = Op::CheckRepo {
            path: "/srv/it's $(touch x) `id`; a b".into(),
        };
        let argv = op.argv(&target(), CP, None).unwrap();
        let last = argv.last().cloned().unwrap();
        assert!(last.ends_with(" '/srv/it'\\''s $(touch x) `id`; a b' check"));
    }

    #[test]
    fn nonce_rules() {
        let nonce = crate::target::new_nonce();
        let set = Op::SetIdentity {
            path: "/r".into(),
            name: "A".into(),
            email: "a@b".into(),
        };
        assert!(set.argv(&target(), CP, None).is_err());
        assert!(set.argv(&target(), CP, Some(&nonce)).is_ok());
        assert!(Op::Probe.argv(&target(), CP, Some(&nonce)).is_err());
    }

    #[test]
    fn shapes_are_enforced() {
        let bad = [
            Op::CheckRepo { path: "".into() },
            Op::CheckRepo {
                path: "a\nb".into(),
            },
            Op::Clone {
                path: "/x".into(),
                url: "ext::sh -c id".into(),
            },
            Op::Clone {
                path: "/x".into(),
                url: "-oProxyCommand=id".into(),
            },
            Op::BinaryUpload { hash: "abc".into() },
            Op::BundleOut {
                repo: "/r".into(),
                base: "a".repeat(40),
                branch: "pacer/../x".into(),
            },
            Op::SessionPipe {
                dir: "/r/.pacer-remote/runs/t-1/1".into(),
            },
            Op::Clean {
                worktree: "/w".into(),
                run_dir: "/d".into(),
                checkout: "/c".into(),
                task: "t-20261211-010203-abcd".into(),
                delete_branch: "pacer/other".into(),
                force: false,
            },
        ];
        for op in bad {
            assert!(op.args().is_err(), "{op:?}");
        }
        let good = Op::SessionPipe {
            dir: "/home/u/.pacer-remote/runs/t-20261211-010203-abcd/2".into(),
        };
        assert!(good.args().is_ok());
        assert!(
            Op::Clone {
                path: "~/code/x".into(),
                url: "https://example.com/o/r.git".into()
            }
            .args()
            .is_ok()
        );
    }

    #[test]
    fn backslash_and_bang_are_refused_for_every_value() {
        for bad in ["/a\\'; touch /tmp/p; '", "/a!b", "/a\\b"] {
            let op = Op::CheckRepo { path: bad.into() };
            assert!(op.argv(&target(), CP, None).is_err(), "{bad}");
            let q = Op::Question { dir: bad.into() };
            assert!(q.argv(&target(), CP, None).is_err(), "{bad}");
        }
        let id = Op::SetIdentity {
            path: "/r".into(),
            name: "A!".into(),
            email: "a@b".into(),
        };
        assert!(
            id.argv(&target(), CP, Some(&crate::target::new_nonce()))
                .is_err()
        );
        assert!(
            Op::CheckRepo {
                path: "/a b/c".into()
            }
            .argv(&target(), CP, None)
            .is_ok()
        );
    }

    #[test]
    fn control_stop_leaves_other_sessions_alone() {
        let argv = control_stop_argv(&target(), CP).unwrap();
        assert_eq!(&argv[..3], ["ssh", "-O", "stop"]);
        assert_eq!(argv.last().map(String::as_str), Some("dev@box.example"));
    }
}
