//! Local verification of a fetched bundle (`prepareClaimedBundle` in
//! `src/plugins/claimed-bundle.ts`). The bundle is opened only in a disposable bare repository
//! that borrows the real object store; nothing is written to the caller's repository.

use crate::{
    error::{Result, SshError},
    host::{MAX_BUNDLE_BYTES, StagedBundle},
    ops::pacer_branch,
    proc::{self, Spec, StdinSource},
    target::new_nonce,
};
use regex::Regex;
use sha2::{Digest, Sha256};
use std::{
    ffi::OsString,
    fs,
    io::Read,
    path::{Path, PathBuf},
    time::Duration,
};

/// A fetched bundle holds at most this many commits above its base.
pub const MAX_COMMITS: u64 = 500;
const GIT_OUTPUT: u64 = 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Verified {
    pub head: String,
    pub commits: u64,
}

fn refuse<T>(why: &str) -> Result<T> {
    Err(SshError::Bundle(why.to_owned()))
}

struct Git<'a> {
    env: &'a [(OsString, OsString)],
    /// The canonical git executable, resolved once from the caller's PATH.
    exe: String,
    /// The caller's HOME, as TypeScript's `cwd: ctx.home`.
    cwd: PathBuf,
}

/// `realpath` of the first executable `git` on the PATH in `env`.
fn pin_git(env: &[(OsString, OsString)]) -> Result<String> {
    let path = env
        .iter()
        .find(|(k, _)| k == "PATH")
        .map(|(_, v)| v.clone());
    for dir in std::env::split_paths(&path.unwrap_or_default()) {
        let candidate = dir.join("git");
        if let Ok(real) = fs::canonicalize(&candidate) {
            let ok = fs::metadata(&real)
                .map(|m| {
                    use std::os::unix::fs::PermissionsExt;
                    m.is_file() && m.permissions().mode() & 0o111 != 0
                })
                .unwrap_or(false);
            if ok && real.is_absolute() {
                return Ok(real.to_string_lossy().into_owned());
            }
        }
    }
    Err(SshError::Bundle("local git is unavailable".into()))
}

impl Git<'_> {
    fn run(&self, args: &[&str], bundle: Option<&Path>, objects: Option<&str>) -> Result<String> {
        let mut argv = vec![self.exe.clone()];
        argv.extend(args.iter().map(|a| (*a).to_owned()));
        let mut spec = Spec::new(argv, Duration::from_secs(10), GIT_OUTPUT);
        spec.cwd = Some(self.cwd.clone());
        spec.env = self
            .env
            .iter()
            .filter(|(k, _)| k == "PATH" || k == "HOME")
            .cloned()
            .collect();
        for (k, v) in [
            ("GIT_CONFIG_NOSYSTEM", "1"),
            ("GIT_CONFIG_GLOBAL", "/dev/null"),
            ("GIT_TERMINAL_PROMPT", "0"),
        ] {
            spec.env.push((k.into(), v.into()));
        }
        if let Some(objects) = objects {
            spec.env
                .push(("GIT_ALTERNATE_OBJECT_DIRECTORIES".into(), objects.into()));
        }
        if let Some(path) = bundle {
            spec.stdin = StdinSource::File(fs::File::open(path)?);
        }
        let out = proc::run(spec)?;
        if out.timed_out || out.overflow {
            return Err(SshError::Bundle(
                "git output or deadline exceeded during bundle verification".into(),
            ));
        }
        if out.code != Some(0) {
            return Err(SshError::Bundle(format!(
                "git {} failed during bundle verification",
                args.iter()
                    .find(|a| !a.starts_with('-'))
                    .copied()
                    .unwrap_or("")
            )));
        }
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
    }
}

fn rehash(path: &Path) -> Result<(u64, String)> {
    let mut file = fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut total = 0u64;
    let mut chunk = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut chunk)?;
        if n == 0 {
            break;
        }
        total += n as u64;
        if total > MAX_BUNDLE_BYTES {
            break;
        }
        hasher.update(&chunk[..n]);
    }
    Ok((
        total,
        hasher
            .finalize()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect(),
    ))
}

/// Verify that `bundle` is exactly `base..branch` of `repo`'s history: the file is the one that
/// was fetched, git accepts it, it carries one head `refs/heads/<branch>` that descends from
/// `base`, it holds 1 to 500 commits, and every author, committer and sign-off is the local
/// repository's `user.email`. `work_dir` holds the disposable inspection repository.
pub fn verify(
    env: &[(OsString, OsString)],
    repo: &Path,
    bundle: &StagedBundle,
    base: &str,
    branch: &str,
    work_dir: &Path,
) -> Result<Verified> {
    if !repo.is_absolute()
        || !(40..=64).contains(&base.len())
        || !base
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
        || !pacer_branch(branch)
    {
        return refuse("persisted bundle identity is invalid");
    }
    if bundle.bytes < 1 || bundle.bytes > MAX_BUNDLE_BYTES {
        return refuse("claimed bundle exceeds the issued size");
    }
    let (bytes, sha) = rehash(&bundle.path)?;
    if bytes != bundle.bytes || sha != bundle.sha256 {
        return refuse("claimed bundle changed during inspection");
    }
    let cwd = env
        .iter()
        .find(|(k, _)| k == "HOME")
        .map(|(_, v)| PathBuf::from(v))
        .filter(|p| p.is_absolute())
        .ok_or_else(|| SshError::Bundle("local home is unavailable".into()))?;
    let git = Git {
        env,
        exe: pin_git(env)?,
        cwd,
    };
    let repo_s = repo.to_string_lossy().into_owned();
    let local_email = git.run(&["-C", &repo_s, "config", "user.email"], None, None)?;
    if local_email.is_empty() || local_email.contains(['\r', '\n', '\0']) {
        return refuse("local git identity is unavailable");
    }
    let base_commit = format!("{base}^{{commit}}");
    if git.run(
        &["-C", &repo_s, "rev-parse", "--verify", &base_commit],
        None,
        None,
    )? != base
    {
        return refuse("bundle base does not match the local repository");
    }
    let format = git.run(
        &["-C", &repo_s, "rev-parse", "--show-object-format"],
        None,
        None,
    )?;
    let want = match format.as_str() {
        "sha1" => 40,
        "sha256" => 64,
        _ => return refuse("unsupported local git object format"),
    };
    if base.len() != want {
        return refuse("bundle base object format differs from repository");
    }
    let path = Some(bundle.path.as_path());
    git.run(
        &["-C", &repo_s, "bundle", "verify", "/dev/fd/0"],
        path,
        None,
    )?;
    let listed = git.run(
        &["-C", &repo_s, "bundle", "list-heads", "/dev/fd/0"],
        path,
        None,
    )?;
    let (head, listed_branch) = listed
        .split_once(" refs/heads/")
        .filter(|(h, b)| {
            (40..=64).contains(&h.len())
                && h.bytes()
                    .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
                && !b.contains('\n')
        })
        .ok_or_else(|| {
            SshError::Bundle("claimed bundle head differs from the persisted branch".into())
        })?;
    if listed_branch != branch {
        return refuse("claimed bundle head differs from the persisted branch");
    }
    let objects = git.run(
        &[
            "-C",
            &repo_s,
            "rev-parse",
            "--path-format=absolute",
            "--git-path",
            "objects",
        ],
        None,
        None,
    )?;
    if !objects.starts_with('/') {
        return refuse("local git object store is unavailable");
    }
    fs::create_dir_all(work_dir)?;
    let inspection: PathBuf = work_dir.join(format!(".bundle-inspect-{}", new_nonce()));
    let result = inspect(
        &git,
        &inspection,
        &format,
        &objects,
        bundle,
        base,
        head,
        branch,
        &local_email,
    );
    fs::remove_dir_all(&inspection).map_err(|_| {
        SshError::Bundle("temporary bundle inspection cleanup failed; cleanup unverified".into())
    })?;
    result
}

#[allow(clippy::too_many_arguments)]
fn inspect(
    git: &Git<'_>,
    inspection: &Path,
    format: &str,
    objects: &str,
    bundle: &StagedBundle,
    base: &str,
    head: &str,
    branch: &str,
    local_email: &str,
) -> Result<Verified> {
    let dir = inspection.to_string_lossy().into_owned();
    git.run(
        &[
            "init",
            "--bare",
            "-q",
            &format!("--object-format={format}"),
            &dir,
        ],
        None,
        None,
    )?;
    let alt = Some(objects);
    let path = Some(bundle.path.as_path());
    let unbundled = git.run(&["-C", &dir, "bundle", "unbundle", "/dev/fd/0"], path, alt)?;
    let commit = format!("{head}^{{commit}}");
    if unbundled != format!("{head} refs/heads/{branch}")
        || git.run(&["-C", &dir, "rev-parse", "--verify", &commit], None, alt)? != head
    {
        return refuse("fetched bundle head changed");
    }
    git.run(
        &["-C", &dir, "merge-base", "--is-ancestor", base, head],
        None,
        alt,
    )?;
    let range = format!("{base}..{head}");
    let count_text = git.run(&["-C", &dir, "rev-list", "--count", &range], None, alt)?;
    let commits: u64 = count_text
        .parse()
        .ok()
        .filter(|n| (1..=MAX_COMMITS).contains(n))
        .ok_or_else(|| SshError::Bundle("claimed bundle commit count is outside 1-500".into()))?;
    let log = git.run(
        &[
            "-C",
            &dir,
            "log",
            "--format=%ae%x00%ce%x00%B%x00%x00",
            &range,
        ],
        None,
        alt,
    )?;
    let records: Vec<&str> = log
        .split("\0\0")
        .filter(|r| !r.trim_matches('\n').is_empty())
        .collect();
    if records.len() as u64 != commits {
        return refuse("claimed bundle commit history is incomplete");
    }
    let signoff = Regex::new(r"(?im)^Signed-off-by:.*<([^>]+)>")
        .map_err(|_| SshError::Bundle("sign-off check unavailable".into()))?;
    for record in records {
        let mut parts = record.trim_start_matches('\n').split('\0');
        let (author, committer) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
        if author.is_empty()
            || committer.is_empty()
            || author != local_email
            || committer != local_email
        {
            return refuse("claimed bundle contains foreign commit identity");
        }
        let body: Vec<&str> = parts.collect();
        for cap in signoff.captures_iter(&body.join("\0")) {
            if &cap[1] != local_email {
                return refuse("claimed bundle contains foreign sign-off identity");
            }
        }
    }
    Ok(Verified {
        head: head.to_owned(),
        commits,
    })
}
