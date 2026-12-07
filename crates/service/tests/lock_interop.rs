use pacer_foundation::{Ctx, lock::{LockOptions, with_lock}};
use std::{fs, path::PathBuf, process::Command, time::Duration};

fn bun_available() -> bool {
    Command::new("bun").arg("--version").output().map(|o| o.status.success()).unwrap_or(false)
}

#[test]
fn cross_runtime_lock_interop() {
    if !bun_available() {
        eprintln!("skipping: bun not on PATH");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().to_path_buf();
    fs::create_dir_all(home.join("state")).unwrap();
    fs::create_dir_all(home.join("tasks")).unwrap();
    fs::create_dir_all(home.join("orca")).unwrap();
    fs::write(home.join("counter.txt"), "0").unwrap();

    let names = ["task-t-20260101-000000-aaaa", "drain", "slots", "clean-t-20260101-000000-aaaa", "jobs", "task-retention", "link", "notifications"];
    for name in names {
        fs::write(home.join("counter.txt"), "0").unwrap();
        // remove stale lock if any
        let _ = fs::remove_file(home.join("orca").join(format!("{name}.lock")));

        let script = format!(r#"
import {{ withLock }} from "./src/core/lock.ts";
const ctx = {{ home: {home:?}, pacerHome: {home:?}, env: {{}}, now: 0 }};
for (let i = 0; i < 200; i++) {{
  await withLock(ctx, {name:?}, async () => {{
    const n = Number(await Bun.file({counter:?}).text());
    await Bun.write({counter:?}, String(n + 1));
  }});
}}
"#, home=home.to_string_lossy(), name=name, counter=home.join("counter.txt").to_string_lossy());
        let mut child = Command::new("bun")
            .arg("-e")
            .arg(&script)
            .current_dir(env!("CARGO_MANIFEST_DIR").to_string() + "/../..")
            .spawn()
            .unwrap();

        let ctx = Ctx::with(home.clone(), home.clone(), Default::default(), 0.0);
        for _ in 0..200 {
            with_lock(&ctx, name, LockOptions { timeout: Duration::from_secs(30), stale: Duration::from_secs(120) }, || {
                let n: i32 = fs::read_to_string(home.join("counter.txt")).unwrap().trim().parse().unwrap();
                fs::write(home.join("counter.txt"), (n + 1).to_string()).unwrap();
            }).unwrap();
        }

        let status = child.wait().unwrap();
        assert!(status.success(), "bun side failed for {name}");
        let final_n: i32 = fs::read_to_string(home.join("counter.txt")).unwrap().trim().parse().unwrap();
        assert_eq!(final_n, 400, "counter mismatch for {name}");
        assert!(!home.join("orca").join(format!("{name}.lock")).exists(), "lock file remained for {name}");
    }
}
