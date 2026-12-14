#![allow(clippy::unwrap_used)]
use crate::{native::Native, options::Options, runner};
use pacer_foundation::Ctx;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{collections::HashMap, fs};
#[test]
fn feed_hash_size_and_smoke_failures_preserve_old_install() {
    for fault in ["sums", "hash", "size", "smoke", "version", "ok"] {
        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path().join("pacer");
        fs::write(&target, "old").unwrap();
        fs::write(tmp.path().join("pacer.bak"), "older backup").unwrap();
        let feed = tmp.path().join("feed/2.0.0");
        fs::create_dir_all(&feed).unwrap();
        let body = match fault {
            "smoke" => b"#!/bin/sh\nexit 1\n".as_slice(),
            "version" => b"#!/bin/sh\necho pacer 9.0.0\n",
            _ => b"#!/bin/sh\necho pacer 2.0.0\n",
        };
        let hash = format!("{:x}", Sha256::digest(body));
        let os = if cfg!(target_os = "macos") {
            "darwin"
        } else {
            "linux"
        };
        let arch = if cfg!(target_arch = "aarch64") {
            "arm64"
        } else {
            "x64"
        };
        let file = format!("pacer-{os}-{arch}");
        let mut downloaded = body.to_vec();
        if fault == "hash" {
            // Same size, still an executable that reports the expected version.
            let at = downloaded.windows(5).position(|w| w == b"pacer").unwrap();
            downloaded[at] = b'P';
        }
        fs::write(feed.join(&file), &downloaded).unwrap();
        fs::write(feed.join("manifest.json"),json!({"version":"2.0.0","assets":[{"os":os,"arch":arch,"file":file,"sha256":hash,"size":body.len()+usize::from(fault=="size") }]}).to_string()).unwrap();
        fs::write(
            feed.join("SHA256SUMS"),
            format!(
                "{}  {file}\n",
                if fault == "sums" {
                    "0".repeat(64)
                } else {
                    hash
                }
            ),
        )
        .unwrap();
        let ctx = Ctx::with(
            tmp.path().into(),
            tmp.path().join("data"),
            HashMap::new(),
            123.0,
        );
        let o = Options {
            to: Some("2.0.0".into()),
            base: Some(format!("file://{}", tmp.path().join("feed").display())),
            no_restart: true,
            no_reinstall: true,
            ..Options::default()
        };
        let result = runner::run(
            &ctx,
            &o,
            "1.0.0",
            &mut Native::new(&ctx, target.clone()),
            &mut |_, _, _| Ok(()),
        );
        if fault == "ok" {
            assert!(result.is_ok(), "{result:?}");
            assert_eq!(fs::read(&target).unwrap(), body);
            assert_eq!(fs::read(tmp.path().join("pacer.bak")).unwrap(), b"old");
            assert_eq!(
                fs::read(ctx.pacer_home.join("setup-health.required")).unwrap(),
                b"1\n"
            );
        } else {
            assert!(result.is_err(), "{fault}");
            assert_eq!(fs::read(target).unwrap(), b"old");
            assert_eq!(
                fs::read(tmp.path().join("pacer.bak")).unwrap(),
                b"older backup"
            );
        }
    }
}

#[cfg(feature = "test-seams")]
#[test]
fn manager_success_requires_health_and_expected_version_for_running_work() {
    use crate::{restart_health, runner::Effects};
    use pacer_install::{
        guard::{Guard, RealInstall},
        roots::InstallRoots,
        service::{Health, Setup},
        service_manager::fake::Fake,
    };
    use std::time::Duration;
    for fault in ["unhealthy", "wrong-version", "wrong-pid", "ok"] {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let data = tmp.path().join("data");
        let target = tmp.path().join("pacer");
        fs::write(&target, "installed executable").unwrap();
        let env = HashMap::from([
            ("HOME".into(), home.display().to_string()),
            ("PACER_HOME".into(), data.display().to_string()),
            (
                "PACER_TEST_SERVICE_LABEL".into(),
                "com.pacer.test.health".into(),
            ),
        ]);
        let ctx = Ctx::with(home, data, env.clone(), 123.0);
        pacer_store::TaskStore::open(&ctx.pacer_home).unwrap().insert(
            &json!({"id":"t-20261214-000000-0001", "rev":1, "brief":{"repo":"/fixture", "goal":"fixture"}, "state":"running", "createdAt":1,"attempts":[]}), 1.0).unwrap();
        assert_eq!(crate::handover::running_work(&ctx, "2.0.0").tasks.len(), 1);
        let roots = InstallRoots::resolve(&env).unwrap();
        let guard = Guard::new(RealInstall::of_account().unwrap(), false);
        let manager_root = tmp.path().join("manager");
        let manager = Fake::new(guard.clone(), manager_root.clone()).with_kind("systemd");
        let setup = Setup {
            roots,
            guard,
            manager: Box::new(manager),
            env,
            exe: target.clone(),
        };
        let svc = setup.service();
        let file = svc.file();
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        let def = pacer_install::render::ServiceDef {
            label: setup.roots.service_label.clone(),
            argv: vec![target.display().to_string(), "serve".into()],
            env: std::collections::BTreeMap::from([(
                "PACER_HOME".into(),
                ctx.pacer_home.display().to_string(),
            )]),
            log: tmp.path().join("serve.log").display().to_string(),
        };
        fs::write(
            &file,
            pacer_install::render::render_unit(&def)
                .unwrap()
                .replace("KillMode=process", "KillMode=control-group"),
        )
        .unwrap();
        fs::create_dir_all(manager_root.join("jobs")).unwrap();
        fs::write(
            manager_root.join(format!("jobs/{}.json", setup.roots.service_label)),
            json!({"loaded":true,"running":true,"pid":std::process::id(),"file":file}).to_string(),
        )
        .unwrap();
        let health = |_: u16, _: Duration| Health {
            ok: fault != "unhealthy",
            pid: Some(if fault == "wrong-pid" {
                1
            } else {
                std::process::id()
            }),
        };
        let mut fx = Native::new(&ctx, target);
        let mut version_calls = 0;
        assert!(
            fx.restart_with(&setup, "2.0.0", &mut |_, expected| {
                assert!(
                    Fake::events(&manager_root)
                        .last()
                        .unwrap()
                        .starts_with("restart ")
                );
                let mut svc = setup.service();
                svc.probe = &health;
                restart_health::wait_for_service(&svc, expected, Duration::ZERO, &mut || {
                    version_calls += 1;
                    Some(
                        if fault == "wrong-version" {
                            "1.0.0"
                        } else {
                            "2.0.0"
                        }
                        .into(),
                    )
                })
            })
            .unwrap()
        );
        assert_eq!(
            fx.restart_warning(),
            (fault != "ok").then_some(restart_health::WARNING)
        );
        assert_eq!(fx.restart_summary().is_some(), fault == "ok");
        if fault == "unhealthy" || fault == "wrong-pid" {
            assert_eq!(version_calls, 0);
        }
        assert_eq!(
            Fake::events(&manager_root),
            [
                format!("daemon-reload {}", setup.roots.service_label),
                format!("restart {}", setup.roots.service_label)
            ]
        );
    }
}
