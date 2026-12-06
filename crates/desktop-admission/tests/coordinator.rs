use pacer_desktop_admission::coordinator::with_coordinator;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn tmp_home(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "pacer-adm-{name}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir_all(&dir).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
    }
    dir
}

fn ensure_admission_table(tx: &rusqlite::Transaction<'_>) {
    tx.execute_batch("CREATE TABLE IF NOT EXISTS admission (id INTEGER PRIMARY KEY CHECK (id = 1), state TEXT NOT NULL)").unwrap();
    let exists: Option<i64> = tx
        .query_row("SELECT 1 FROM admission WHERE id=1", [], |r| r.get(0))
        .ok();
    if exists.is_none() {
        tx.execute(
            "INSERT INTO admission(id,state) VALUES(1,'{\"schema\":1,\"counter\":0}')",
            [],
        )
        .unwrap();
    }
}

fn read_counter(tx: &rusqlite::Transaction<'_>) -> i64 {
    let s: String = tx
        .query_row("SELECT state FROM admission WHERE id=1", [], |r| r.get(0))
        .unwrap();
    let v: serde_json::Value = serde_json::from_str(&s).unwrap();
    v.get("counter").and_then(|v| v.as_i64()).unwrap_or(0)
}

fn write_counter(tx: &rusqlite::Transaction<'_>, n: i64) {
    let s = format!("{{\"schema\":1,\"counter\":{n}}}");
    tx.execute("UPDATE admission SET state=?1 WHERE id=1", [s])
        .unwrap();
}

#[test]
fn two_process_race_no_lost_update() {
    let home = tmp_home("race");
    // initialize state
    with_coordinator(&home, |tx| {
        ensure_admission_table(tx);
        write_counter(tx, 0);
        Ok(())
    })
    .unwrap();

    // TS worker script: increment counter 200 times under the coordinator
    let ts_script = r#"
import { withDesktopCoordinator } from "./src/update/desktop/coordinator.ts";
import { makeCtx } from "./src/ctx.ts";
const home = process.argv[1];
const n = Number(process.argv[2] || "200");
const ctx = makeCtx({ home, pacerHome: home, env: {} });
for (let i = 0; i < n; i++) {
  withDesktopCoordinator(ctx, (db) => {
    db.exec("CREATE TABLE IF NOT EXISTS admission (id INTEGER PRIMARY KEY CHECK (id = 1), state TEXT NOT NULL)");
    const row = db.query("SELECT state FROM admission WHERE id=1").get();
    if (!row) {
      db.query("INSERT INTO admission(id,state) VALUES(1,?)").run(JSON.stringify({schema:1,counter:1}));
      return;
    }
    const s = JSON.parse(row.state);
    s.counter = (s.counter || 0) + 1;
    db.query("UPDATE admission SET state=? WHERE id=1").run(JSON.stringify(s));
  });
}
console.log("ok");
"#;

    let child = Command::new("bun")
        .arg("-e")
        .arg(ts_script)
        .arg(&home)
        .arg("200")
        .current_dir(repo_root())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();

    // Rust side: increment 200 times
    for _ in 0..200 {
        with_coordinator(&home, |tx| {
            ensure_admission_table(tx);
            let c = read_counter(tx);
            write_counter(tx, c + 1);
            Ok(())
        })
        .unwrap();
    }

    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "ts worker failed: {} {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );

    let final_count = with_coordinator(&home, |tx| {
        ensure_admission_table(tx);
        Ok(read_counter(tx))
    })
    .unwrap();
    assert_eq!(final_count, 400);

    let _ = fs::remove_dir_all(&home);
}
