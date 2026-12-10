#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Bundle fetch and local verification with real git and a stub `ssh` that serves the bytes.

mod common;

use common::Stub;
use pacer_ssh::{
    HostTarget, SshError, bundle,
    host::{BundleRequest, MAX_BUNDLE_BYTES},
};
use std::{
    fs,
    io::Write,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

fn git(dir: &Path, args: &[&str], stdin: Option<&str>) -> String {
    let mut cmd = Command::new("git");
    cmd.arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("HOME", dir)
        .stdin(if stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().unwrap();
    if let Some(text) = stdin {
        child
            .stdin
            .take()
            .unwrap()
            .write_all(text.as_bytes())
            .unwrap();
    }
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

struct Fixture {
    local: PathBuf,
    base: String,
    bundle: PathBuf,
}

/// A local repository, a remote clone with `commits` more commits on `pacer/t`, and the bundle.
fn fixture(root: &Path, commits: usize, author: &str, body: &str) -> Fixture {
    let local = root.join("local");
    fs::create_dir_all(&local).unwrap();
    git(&local, &["init", "-q", "-b", "main"], None);
    git(&local, &["config", "user.email", "a@example.com"], None);
    git(&local, &["config", "user.name", "A"], None);
    git(
        &local,
        &["commit", "-q", "--allow-empty", "-m", "base"],
        None,
    );
    let base = git(&local, &["rev-parse", "HEAD"], None);
    let remote = root.join("remote");
    git(
        root,
        &[
            "clone",
            "-q",
            local.to_str().unwrap(),
            remote.to_str().unwrap(),
        ],
        None,
    );
    let mut stream = String::new();
    for i in 0..commits {
        stream.push_str("commit refs/heads/pacer/t\n");
        stream.push_str(&format!(
            "author A <{author}> {} +0000\n",
            1_700_000_000 + i
        ));
        stream.push_str(&format!(
            "committer A <{author}> {} +0000\n",
            1_700_000_000 + i
        ));
        let message = format!("c{i}{body}");
        stream.push_str(&format!("data {}\n{message}\n", message.len()));
        if i == 0 {
            stream.push_str(&format!("from {base}\n"));
        }
        stream.push('\n');
    }
    git(&remote, &["fast-import", "--quiet"], Some(&stream));
    let bundle = root.join("out.bundle");
    git(
        &remote,
        &[
            "bundle",
            "create",
            bundle.to_str().unwrap(),
            &format!("{base}..pacer/t"),
        ],
        None,
    );
    Fixture {
        local,
        base,
        bundle,
    }
}

fn target() -> HostTarget {
    HostTarget::new("box", "dev@box.example").unwrap()
}

fn fetch(stub: &Stub, fx: &Fixture, max: u64) -> Result<pacer_ssh::host::StagedBundle, SshError> {
    fs::copy(&fx.bundle, stub.bin.join("bundle.file")).unwrap();
    stub.mode("bundle");
    let request = BundleRequest {
        repo: "/home/u/work/repo",
        base: &fx.base,
        branch: "pacer/t",
        timeout_ms: 20_000,
        max_bytes: max,
    };
    stub.host
        .fetch_bundle(&target(), &request, &stub.tmp.path().join("staging"))
}

fn verify(
    stub: &Stub,
    fx: &Fixture,
    staged: &pacer_ssh::host::StagedBundle,
    branch: &str,
) -> Result<bundle::Verified, SshError> {
    bundle::verify(
        stub.host.env(),
        &fx.local,
        staged,
        &fx.base,
        branch,
        &stub.tmp.path().join("work"),
    )
}

#[test]
fn a_clean_bundle_is_fetched_and_verified() {
    let stub = Stub::new("bundle");
    let fx = fixture(stub.tmp.path(), 3, "a@example.com", "");
    let staged = fetch(&stub, &fx, MAX_BUNDLE_BYTES).unwrap();
    let mode = fs::metadata(&staged.path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
    assert_eq!(
        fs::read(&staged.path).unwrap(),
        fs::read(&fx.bundle).unwrap()
    );
    let verified = verify(&stub, &fx, &staged, "pacer/t").unwrap();
    assert_eq!(verified.commits, 3);
    let remote_head = git(
        &stub.tmp.path().join("remote"),
        &["rev-parse", "pacer/t"],
        None,
    );
    assert_eq!(verified.head, remote_head);
    // The caller's repository is untouched: the bundle's commits are not in it.
    let probe = Command::new("git")
        .arg("-C")
        .arg(&fx.local)
        .args(["cat-file", "-e", &remote_head])
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .output()
        .unwrap();
    assert!(!probe.status.success());
    // Logged-in shell chatter before the marker was dropped.
    assert!(!fs::read(&staged.path).unwrap().starts_with(b"__PACER"));
    let work = stub.tmp.path().join("work");
    assert_eq!(
        fs::read_dir(&work).unwrap().count(),
        0,
        "inspection repository removed"
    );
}

// Scenario 4: a bundle over 500 commits is refused.
#[test]
fn a_bundle_over_500_commits_is_refused() {
    let stub = Stub::new("bundle");
    let fx = fixture(stub.tmp.path(), 501, "a@example.com", "");
    let staged = fetch(&stub, &fx, MAX_BUNDLE_BYTES).unwrap();
    let err = verify(&stub, &fx, &staged, "pacer/t").unwrap_err();
    assert!(err.to_string().contains("outside 1-500"), "{err}");
    let ok = fixture_ok_boundary(&stub);
    assert_eq!(ok, 500);
}

fn fixture_ok_boundary(stub: &Stub) -> u64 {
    let root = stub.tmp.path().join("b500");
    fs::create_dir_all(&root).unwrap();
    let fx = fixture(&root, 500, "a@example.com", "");
    let staged = fetch(stub, &fx, MAX_BUNDLE_BYTES).unwrap();
    bundle::verify(
        stub.host.env(),
        &fx.local,
        &staged,
        &fx.base,
        "pacer/t",
        &root.join("work"),
    )
    .unwrap()
    .commits
}

// Scenario 4: a bundle over 50 MB is refused, and nothing is left behind.
#[test]
fn a_bundle_over_the_size_bound_is_refused_and_removed() {
    let stub = Stub::new("huge");
    let staging = stub.tmp.path().join("staging");
    let base = "a".repeat(40);
    let request = |max_bytes, timeout_ms| BundleRequest {
        repo: "/r",
        base: &base,
        branch: "pacer/t",
        timeout_ms,
        max_bytes,
    };
    let err = stub
        .host
        .fetch_bundle(&target(), &request(MAX_BUNDLE_BYTES, 30_000), &staging)
        .unwrap_err();
    assert!(matches!(err, SshError::TooLarge(_)), "{err}");
    assert_eq!(fs::read_dir(&staging).unwrap().count(), 0);
    assert!(
        stub.host
            .fetch_bundle(&target(), &request(MAX_BUNDLE_BYTES + 1, 30_000), &staging)
            .is_err(),
        "the bound itself cannot be raised"
    );
}

#[test]
fn a_small_issued_bound_refuses_a_larger_bundle() {
    let stub = Stub::new("bundle");
    let fx = fixture(stub.tmp.path(), 20, "a@example.com", "");
    let err = fetch(&stub, &fx, 300).unwrap_err();
    assert!(matches!(err, SshError::TooLarge(_)), "{err}");
}

#[test]
fn foreign_identities_and_signoffs_are_refused() {
    let stub = Stub::new("bundle");
    let fx = fixture(stub.tmp.path(), 2, "other@example.com", "");
    let staged = fetch(&stub, &fx, MAX_BUNDLE_BYTES).unwrap();
    let err = verify(&stub, &fx, &staged, "pacer/t").unwrap_err();
    assert!(err.to_string().contains("foreign commit identity"), "{err}");

    let root = stub.tmp.path().join("signoff");
    fs::create_dir_all(&root).unwrap();
    let fx = fixture(
        &root,
        2,
        "a@example.com",
        "\n\nSigned-off-by: Z <z@example.com>",
    );
    let staged = fetch(&stub, &fx, MAX_BUNDLE_BYTES).unwrap();
    let err = bundle::verify(
        stub.host.env(),
        &fx.local,
        &staged,
        &fx.base,
        "pacer/t",
        &root.join("work"),
    )
    .unwrap_err();
    assert!(
        err.to_string().contains("foreign sign-off identity"),
        "{err}"
    );
}

#[test]
fn the_head_must_be_the_persisted_branch_and_the_file_unchanged() {
    let stub = Stub::new("bundle");
    let fx = fixture(stub.tmp.path(), 2, "a@example.com", "");
    let staged = fetch(&stub, &fx, MAX_BUNDLE_BYTES).unwrap();
    let err = verify(&stub, &fx, &staged, "pacer/other").unwrap_err();
    assert!(err.to_string().contains("head differs"), "{err}");
    assert!(verify(&stub, &fx, &staged, "main").is_err());
    let mut file = fs::OpenOptions::new()
        .append(true)
        .open(&staged.path)
        .unwrap();
    file.write_all(b"x").unwrap();
    let err = verify(&stub, &fx, &staged, "pacer/t").unwrap_err();
    assert!(
        err.to_string().contains("changed during inspection"),
        "{err}"
    );
}

#[test]
fn a_failed_remote_command_leaves_no_file() {
    let stub = Stub::new("255");
    let staging = stub.tmp.path().join("staging");
    let base = "a".repeat(40);
    let request = |max_bytes, timeout_ms| BundleRequest {
        repo: "/r",
        base: &base,
        branch: "pacer/t",
        timeout_ms,
        max_bytes,
    };
    let err = stub
        .host
        .fetch_bundle(&target(), &request(MAX_BUNDLE_BYTES, 5000), &staging)
        .unwrap_err();
    assert!(matches!(err, SshError::ConnectionFailed));
    assert_eq!(fs::read_dir(&staging).unwrap().count(), 0);
}
