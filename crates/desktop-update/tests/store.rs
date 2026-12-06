use pacer_desktop_update::{parse_update_record, read_update, request_fingerprint, write_update};
use serde_json::json;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn tmp_home(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "pacer-du-{name}-{}-{}",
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

fn bun_write_record(home: &Path, installation_id: &str) {
    // Write a record using the TS store so we get a TS-authored file.
    let script = format!(
        r#"
import {{ readUpdate, writeUpdate }} from "./src/update/desktop/store.ts";
import {{ makeCtx }} from "./src/ctx.ts";
const home = process.argv[1];
const ctx = makeCtx({{ home, pacerHome: home, env: {{}} }});
const rec = readUpdate(ctx, {installation_id:?});
// advance once to create the file
writeUpdate(ctx, {{ ...rec, autoDownload: true }}, rec.revision);
"#
    );
    let status = Command::new("bun")
        .arg("-e")
        .arg(&script)
        .arg(home)
        .current_dir(repo_root())
        .status()
        .unwrap();
    assert!(status.success(), "bun write failed");
}

fn bun_read_record_bytes(home: &Path, installation_id: &str) -> Vec<u8> {
    fs::read(
        home.join("desktop-updates")
            .join(format!("{installation_id}.json")),
    )
    .unwrap()
}

#[test]
fn ts_written_record_is_read_and_rewritten_byte_for_byte() {
    let home = tmp_home("byteparity");
    let id = "desktop-fixture";
    bun_write_record(&home, id); // TS writes rev 0->1

    let record = read_update(&home, id).unwrap().expect("record exists");
    let rev = record.revision().unwrap();
    assert_eq!(rev, 1);

    // Rust reads and rewrites (rev 1->2)
    write_update(&home, &record, Some(rev)).unwrap();
    let rust_bytes = bun_read_record_bytes(&home, id);

    // TS reads same rev 1 state and writes (rev 1->2) in a fresh home
    let home2 = tmp_home("byteparity2");
    bun_write_record(&home2, id); // TS writes rev 0->1
    let script = format!(
        r#"
import {{ readUpdate, writeUpdate }} from "./src/update/desktop/store.ts";
import {{ makeCtx }} from "./src/ctx.ts";
const home = process.argv[1];
const ctx = makeCtx({{ home, pacerHome: home, env: {{}} }});
const rec = readUpdate(ctx, {id:?});
writeUpdate(ctx, rec, rec.revision);
"#
    );
    let status = Command::new("bun")
        .arg("-e")
        .arg(&script)
        .arg(&home2)
        .current_dir(repo_root())
        .status()
        .unwrap();
    assert!(status.success(), "bun rewrite failed");
    let ts_bytes = bun_read_record_bytes(&home2, id);

    assert_eq!(
        rust_bytes, ts_bytes,
        "Rust rewrite must be byte-identical to TS rewrite"
    );

    let _ = fs::remove_dir_all(&home);
    let _ = fs::remove_dir_all(&home2);
}

#[test]
fn wire_json_round_trips() {
    let wire: serde_json::Value = serde_json::from_str(include_str!(
        "../../../test/fixtures/desktop-update/wire.json"
    ))
    .unwrap();
    let record = wire.get("record").unwrap();
    let parsed = parse_update_record(record).expect("wire record parses");
    // round trip through Value preserves fields
    let out = parsed.as_value();
    assert_eq!(out.get("schema").and_then(|v| v.as_u64()), Some(1));
    assert_eq!(
        out.get("installationId").and_then(|v| v.as_str()),
        Some("desktop-fixture")
    );
    assert_eq!(out.get("phase").and_then(|v| v.as_str()), Some("ready"));
    assert_eq!(out.get("revision").and_then(|v| v.as_u64()), Some(0));
    // request_fingerprint works
    let fp = request_fingerprint(&json!({"version":"1.1.0","clientId":"desktop-client"}));
    assert_eq!(fp.len(), 64);
}

#[test]
fn cas_conflict_and_legacy_lock_refusal_texts_equal_ts() {
    let home = tmp_home("cas");
    let id = "desktop-fixture";
    bun_write_record(&home, id);
    let record = read_update(&home, id).unwrap().unwrap();
    let rev = record.revision().unwrap();

    // stale revision
    let err = write_update(&home, &record, Some(rev - 1)).unwrap_err();
    assert_eq!(format!("{:?}", err.code), "Conflict");
    assert_eq!(err.message, "Desktop update conflict: revision changed");
    assert_eq!(
        err.hint.as_deref(),
        Some("Read the current status and retry.")
    );

    // legacy lock
    let dir = home.join("desktop-updates");
    fs::write(dir.join(format!("{id}.lock")), "{}").unwrap();
    let err2 = write_update(&home, &record, Some(rev)).unwrap_err();
    assert_eq!(format!("{:?}", err2.code), "Conflict");
    assert_eq!(
        err2.message,
        "Desktop update conflict: installation is locked"
    );
    assert_eq!(
        err2.hint.as_deref(),
        Some("Retain the legacy lock for recovery.")
    );

    let _ = fs::remove_dir_all(&home);
}
