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
        fs::write(
            feed.join(&file),
            if fault == "hash" { b"bad" } else { body },
        )
        .unwrap();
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
            assert!(!tmp.path().join("pacer.bak").exists());
        }
    }
}
