#![allow(clippy::unwrap_used)]
//! Execute the actual management argv via stub SSH and isolated local login shells.
use pacer_foundation::Ctx;
use pacer_ssh::{
    HostTarget, Op,
    management::{HostRunner, ManagementHost},
};
use std::{fs, os::unix::fs::PermissionsExt, path::Path, process::Command};

#[test]
fn fish_csh_and_sh_execute_multiline_scripts_and_preserve_hostile_words() {
    let fish = std::env::var("PACER_TEST_FISH").ok();
    let shells = [
        Some("/bin/sh".to_owned()),
        Some("/bin/csh".to_owned()),
        fish,
    ];
    if shells[2].is_none() {
        eprintln!("fish UNVERIFIED: set PACER_TEST_FISH to exercise fish");
    }
    for shell in shells.into_iter().flatten() {
        if !Path::new(&shell).is_file() {
            continue;
        }
        let dir = tempfile::Builder::new()
            .prefix("pacer-shell-")
            .tempdir_in("/tmp")
            .unwrap();
        let bin = dir.path().join("bin");
        fs::create_dir(&bin).unwrap();
        // Fixed stub, never calls ssh. -f/--no-config prevents loading user shell startup.
        let flags = if shell.ends_with("fish") {
            "--no-config"
        } else if shell.ends_with("csh") {
            "-f"
        } else {
            ""
        };
        fs::write(
            bin.join("ssh"),
            format!("#!/bin/sh\nfor last; do :; done\nexec '{shell}' {flags} -c \"$last\"\n"),
        )
        .unwrap();
        fs::set_permissions(bin.join("ssh"), fs::Permissions::from_mode(0o700)).unwrap();
        let home = dir.path().join("home");
        fs::create_dir(&home).unwrap();
        let repo = home.join("it's $() `id`; back\\slash! with spaces");
        fs::create_dir(&repo).unwrap();
        let out = Command::new("git")
            .args(["init", "-q"])
            .arg(&repo)
            .env("HOME", &home)
            .output()
            .unwrap();
        assert!(out.status.success());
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
        let name = "A '\\! $(touch SHOULD_NOT_EXIST) `id`";
        let email = "a@example.invalid";
        let op = Op::SetIdentity {
            path: repo.display().to_string(),
            name: name.into(),
            email: email.into(),
        };
        let result = runner.run(&target, &op).unwrap();
        assert!(result.ok(), "{shell}: {result:?}");
        let probe = runner
            .run(
                &target,
                &Op::CheckRepo {
                    path: repo.display().to_string(),
                },
            )
            .unwrap();
        assert!(probe.ok(), "{shell}: {probe:?}");
        assert!(
            probe.stdout.contains(&format!("name={name}\n")),
            "{shell}: {probe:?}"
        );
        assert!(!Path::new("SHOULD_NOT_EXIST").exists());
        assert!(!home.join("SHOULD_NOT_EXIST").exists());
    }
}
