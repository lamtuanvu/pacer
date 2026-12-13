#![allow(clippy::unwrap_used)]
//! Local-only execution of real management scripts. No real SSH or remote Git transport.
use pacer_foundation::Ctx;
use pacer_ssh::{
    HostTarget, Op,
    management::{HostRunner, ManagementHost},
};
use std::{fs, os::unix::fs::PermissionsExt, path::Path, process::Command};

#[test]
fn sh_management_scripts() {
    exercise("/bin/sh");
}

#[test]
#[ignore = "CI need not have fish/csh; explicit S5.10 gate requires both (PACER_TEST_FISH and /bin/csh)"]
fn required_fish_csh_management_scripts() {
    let fish = std::env::var("PACER_TEST_FISH")
        .unwrap_or_else(|_| panic!("explicit shell gate requires PACER_TEST_FISH"));
    // Check every prerequisite first: missing shells fail, never silently skip.
    for shell in [fish.as_str(), "/bin/csh", "/bin/sh"] {
        assert!(
            Path::new(shell).is_file(),
            "required shell missing: {shell}"
        );
    }
    exercise(&fish);
    exercise("/bin/csh");
}

fn git(home: &Path, args: &[&str]) -> String {
    let result = Command::new("/usr/bin/git")
        .args(args)
        .env_clear()
        .env("HOME", home)
        .env("PATH", "/usr/bin:/bin")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    String::from_utf8_lossy(&result.stdout).trim().into()
}
fn exercise(shell: &str) {
    assert!(
        Path::new(shell).is_file(),
        "required shell missing: {shell}"
    );
    eprintln!("SHELL {shell}: START clone, identity, clean, framing, newline refusal");
    let dir = tempfile::Builder::new()
        .prefix("pacer-shell-")
        .tempdir_in("/tmp")
        .unwrap();
    let bin = dir.path().join("bin");
    fs::create_dir(&bin).unwrap();
    let flags = if shell.ends_with("fish") {
        "--no-config"
    } else if shell.ends_with("csh") {
        "-f"
    } else {
        ""
    };
    // Execute the actual login bootstrap, then corrupt only framing/status for negative cases.
    fs::write(
        bin.join("ssh"),
        format!(
            r#"#!/bin/sh
for last; do :; done
d=$(dirname "$0")
'{shell}' {flags} -c "$last" > "$d/output"
status=$?
mode=$(cat "$d/mode" 2>/dev/null)
case "$mode" in
 wrong) sed 's/__PACER_DONE__=.*/__PACER_DONE__=00000000-0000-4000-8000-000000000000/' "$d/output" ;;
 trailing) cat "$d/output"; printf extra ;;
 nonzero) cat "$d/output"; exit 23 ;;
 *) cat "$d/output" ;;
esac
exit "$status"
"#
        ),
    )
    .unwrap();
    fs::set_permissions(bin.join("ssh"), fs::Permissions::from_mode(0o700)).unwrap();
    let home = dir.path().join("home");
    fs::create_dir(&home).unwrap();
    let source = home.join("source ' \\ ! $() `id`");
    git(&home, &["init", "-q", source.to_str().unwrap()]);
    git(
        &home,
        &[
            "-C",
            source.to_str().unwrap(),
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "fixture",
        ],
    );
    let url = "https://example.invalid/acme/app.git";
    // Git rewrites this validated HTTPS URL to a disposable local repository, never a host.
    git(
        &home,
        &[
            "config",
            "--global",
            &format!("url.{}.insteadOf", source.display()),
            url,
        ],
    );
    let repo = home.join("it's $() `id`; back\\slash! with spaces");
    let ctx = Ctx::with(
        home.clone(),
        dir.path().join("pacer"),
        [
            ("PATH".into(), format!("{}:/usr/bin:/bin", bin.display())),
            ("HOME".into(), home.display().to_string()),
        ]
        .into_iter()
        .collect(),
        123.0,
    );
    let runner = ManagementHost::new(&ctx);
    let target = HostTarget::new("box", "box").unwrap();
    let clone = Op::Clone {
        path: repo.display().to_string(),
        url: url.into(),
    };
    let result = runner.run(&target, &clone).unwrap();
    assert!(result.ok(), "{shell}: clone {result:?}");
    assert!(repo.join(".git").is_dir());
    // Existing checkout is refused; the script still emits a valid marker on nonzero exit.
    let result = runner.run(&target, &clone).unwrap();
    assert!(
        result.completed && result.code != 0 && !result.ok(),
        "{shell}: {result:?}"
    );
    let name = "A '\\! $(touch SHOULD_NOT_EXIST) `id`";
    let identity = Op::SetIdentity {
        path: repo.display().to_string(),
        name: name.into(),
        email: "a@example.invalid".into(),
    };
    assert!(runner.run(&target, &identity).unwrap().ok());
    assert_eq!(
        git(
            &home,
            &[
                "-C",
                repo.to_str().unwrap(),
                "config",
                "--local",
                "user.name"
            ]
        ),
        name
    );
    for mode in ["wrong", "trailing", "nonzero"] {
        fs::write(bin.join("mode"), mode).unwrap();
        let result = runner.run(&target, &identity).unwrap();
        assert!(!result.ok(), "{shell}: {mode}: {result:?}");
        assert_eq!(
            result.completed,
            mode == "nonzero",
            "{shell}: {mode}: {result:?}"
        );
    }
    fs::remove_file(bin.join("mode")).unwrap();
    for op in [
        Op::SetIdentity {
            path: repo.display().to_string(),
            name: "bad\nname".into(),
            email: "a@example.invalid".into(),
        },
        Op::Clone {
            path: format!("{}\nbad", repo.display()),
            url: url.into(),
        },
    ] {
        assert!(
            runner.run(&target, &op).is_err(),
            "{shell}: newline must be refused"
        );
    }
    let id = "t-20261214-010101-aaaa";
    let worktree = home.join(format!(
        ".pacer-remote/worktrees/hostile ' \\ ! $() `id`/{id}-1"
    ));
    fs::create_dir_all(worktree.parent().unwrap()).unwrap();
    let branch = format!("pacer/{id}-1");
    git(
        &home,
        &[
            "-C",
            repo.to_str().unwrap(),
            "worktree",
            "add",
            "-q",
            "-b",
            &branch,
            worktree.to_str().unwrap(),
        ],
    );
    let run_dir = home.join(format!(".pacer-remote/runs/{id}/1"));
    fs::create_dir_all(&run_dir).unwrap();
    let clean = Op::Clean {
        worktree: worktree.display().to_string(),
        run_dir: run_dir.display().to_string(),
        checkout: repo.display().to_string(),
        task: id.into(),
        delete_branch: branch.clone(),
        force: false,
    };
    fs::write(worktree.join("dirty"), "untransferred fixture").unwrap();
    let result = runner.run(&target, &clean).unwrap();
    assert!(
        result.completed && !result.ok(),
        "{shell}: dirty clean {result:?}"
    );
    assert!(worktree.exists() && run_dir.exists());
    fs::remove_file(worktree.join("dirty")).unwrap();
    let result = runner.run(&target, &clean).unwrap();
    assert!(result.ok(), "{shell}: clean {result:?}");
    assert!(!worktree.exists() && !run_dir.parent().unwrap().exists());
    assert!(
        !git(
            &home,
            &["-C", repo.to_str().unwrap(), "branch", "--list", &branch]
        )
        .contains(&branch)
    );
    assert!(!Path::new("SHOULD_NOT_EXIST").exists() && !home.join("SHOULD_NOT_EXIST").exists());
    eprintln!("SHELL {shell}: PASS clone, identity, clean, framing, newline refusal");
}
