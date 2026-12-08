#![allow(clippy::unwrap_used)]
//! Cross-runtime lock interop for the names the service loops use.
//!
//! A Bun writer and the Rust `with_lock` increment one counter 200 times each
//! under the same on-disk lock. The final value must be 400 and the lock file
//! must be released. Both runtimes already share the protocol; this guards
//! regressions in either writer.

use pacer_foundation::{
    Ctx,
    lock::{LockOptions, with_lock},
};
use std::{fs, path::Path, process::Command};

const NAMES: &[&str] = &[
    "task-t-20260101-000000-aaaa",
    "drain",
    "slots",
    "clean-t-20260101-000000-aaaa",
    "jobs",
    "task-retention",
    "link",
    "notifications",
];

const BUN_WRITER: &str = r#"
const { withLock } = await import("./src/core/lock.ts");
const fs = await import("node:fs");
const ctx = { pacerHome: process.env.PACER_HOME, home: process.env.HOME, env: {}, now: Date.now() / 1000 };
const counter = process.env.COUNTER;
const name = process.env.LOCK_NAME;
for (let i = 0; i < 200; i++) {
  await withLock(ctx, name, () => {
    const n = Number(fs.readFileSync(counter, "utf8") || "0");
    fs.writeFileSync(counter, String(n + 1));
  });
}
"#;

fn bun_available() -> bool {
    Command::new("bun")
        .arg("--version")
        .output()
        .is_ok_and(|output| output.status.success())
}

fn repo_root() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap()
}

fn increment(ctx: &Ctx, name: &str, counter: &Path) {
    with_lock(ctx, name, LockOptions::default(), || {
        let current = fs::read_to_string(counter).unwrap_or_default();
        let value = current.trim().parse::<u64>().unwrap_or(0) + 1;
        fs::write(counter, value.to_string()).unwrap();
    })
    .unwrap();
}

#[test]
fn bun_and_rust_share_the_lock_protocol() {
    if !bun_available() {
        eprintln!("skipping cross-runtime lock interop: bun is not on PATH");
        return;
    }
    let root = repo_root();
    for name in NAMES {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().to_path_buf();
        let pacer_home = home.join(".pacer");
        fs::create_dir_all(&pacer_home).unwrap();
        let counter = home.join("counter.txt");
        fs::write(&counter, "0").unwrap();
        let ctx = Ctx::with(home.clone(), pacer_home.clone(), Default::default(), 0.0);

        let mut child = Command::new("bun")
            .args(["-e", BUN_WRITER])
            .current_dir(&root)
            .env("HOME", &home)
            .env("PACER_HOME", &pacer_home)
            .env("COUNTER", &counter)
            .env("LOCK_NAME", name)
            .spawn()
            .unwrap();

        for _ in 0..200 {
            increment(&ctx, name, &counter);
        }
        let status = child.wait().unwrap();
        assert!(status.success(), "bun lock writer failed for {name}");

        let final_value = fs::read_to_string(&counter).unwrap();
        assert_eq!(
            final_value, "400",
            "lock {name} lost increments: {final_value}"
        );
        assert!(
            !pacer_home
                .join("orca")
                .join(format!("{name}.lock"))
                .exists(),
            "lock {name} was left behind"
        );
    }
}
