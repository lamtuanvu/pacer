//! Byte-compatible port of `src/serve/app-auth.ts:16-66`: the local app
//! `codes.json` and `sessions.json` auth stores. `open` uses `create_code`
//! to seed a one-time code and `clear_sessions` to sign out.

use pacer_foundation::Ctx;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::Write,
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
};

pub const SESSION_SECONDS: f64 = 30.0 * 86_400.0;

fn hash(value: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(value.as_bytes());
    hex::encode(hasher.finalize())
}

fn path(ctx: &Ctx, store: &str) -> std::path::PathBuf {
    ctx.pacer_home.join("app").join(format!("{store}.json"))
}

/// Reads the store, dropping expired entries (mirrors `read` in app-auth.ts).
fn read(ctx: &Ctx, store: &str) -> Vec<Value> {
    let content = match fs::read_to_string(path(ctx, store)) {
        Ok(content) => content,
        Err(_) => return Vec::new(),
    };
    let parsed: Value = match serde_json::from_str(&content) {
        Ok(parsed) => parsed,
        Err(_) => return Vec::new(),
    };
    let Some(records) = parsed.as_array() else {
        return Vec::new();
    };
    records
        .iter()
        .filter(|record| {
            let Some(h) = record.get("hash").and_then(Value::as_str) else {
                return false;
            };
            h.len() == 64
                && h.bytes().all(|b| b.is_ascii_hexdigit())
                && record
                    .get("expiresAt")
                    .and_then(Value::as_f64)
                    .is_some_and(|expires| expires > ctx.now)
        })
        .cloned()
        .collect()
}

fn write(ctx: &Ctx, store: &str, records: &[Value]) {
    let dir = ctx.pacer_home.join("app");
    fs::create_dir_all(&dir).ok();
    let _ = fs::set_permissions(&dir, fs::Permissions::from_mode(0o700));
    let file = path(ctx, store);
    let temp = dir.join(format!(
        ".{store}.{}.tmp",
        rand_hex(12)
    ));
    let result = (|| {
        let mut handle = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temp)?;
        handle.write_all(serde_json::to_string(records)?.as_bytes())?;
        handle.write_all(b"\n")?;
        handle.flush()?;
        fs::rename(&temp, &file)?;
        Ok::<_, std::io::Error>(())
    })();
    let _ = result;
    let _ = fs::remove_file(&temp);
}

fn create(ctx: &Ctx, store: &str, seconds: f64) -> String {
    let value = rand_hex(32);
    let mut records = read(ctx, store);
    records.push(json!({ "hash": hash(&value), "expiresAt": ctx.now + seconds }));
    write(ctx, store, &records);
    value
}

/// A 60-second browser sign-in code (`createCode` in app-auth.ts).
pub fn create_code(ctx: &Ctx) -> String {
    create(ctx, "codes", 60.0)
}

/// Sign every app session out (`clearSessions` in app-auth.ts).
pub fn clear_sessions(ctx: &Ctx) {
    write(ctx, "sessions", &[]);
}

/// `randomBytes(n).toString("hex")` for temp-file names and auth values.
fn rand_hex(bytes: usize) -> String {
    use rand::RngCore;
    let mut buf = vec![0u8; bytes];
    rand::rng().fill_bytes(&mut buf);
    hex::encode(buf)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{collections::HashMap, path::Path};

    fn ctx_at(home: &Path, now: f64) -> Ctx {
        Ctx::with(
            home.to_path_buf(),
            home.join(".pacer"),
            HashMap::new(),
            now,
        )
    }

    #[test]
    fn create_code_writes_a_hashed_record_and_clear_empties_sessions() {
        let tmp = tempfile::tempdir().unwrap();
        let ctx = ctx_at(tmp.path(), 1_800_000_000.0);
        let code = create_code(&ctx);
        assert_eq!(code.len(), 64);
        let list: Vec<Value> =
            serde_json::from_str(&fs::read_to_string(path(&ctx, "codes")).unwrap()).unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0]["hash"], json!(hash(&code)));
        assert_eq!(list[0]["expiresAt"], json!(1_800_000_060.0));

        clear_sessions(&ctx);
        let sessions: Vec<Value> =
            serde_json::from_str(&fs::read_to_string(path(&ctx, "sessions")).unwrap()).unwrap();
        assert!(sessions.is_empty());
    }

    #[test]
    fn read_drops_expired_and_malformed_records() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join(".pacer").join("app");
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("codes.json"),
            r#"[
                {"hash": "fff", "expiresAt": 999},
                {"hash": "aabb", "expiresAt": 999},
                {"hash": "00", "expiresAt": 1}
            ]"#,
        )
        .unwrap();
        let ctx = ctx_at(tmp.path(), 100.0);
        assert!(read(&ctx, "codes").is_empty());
    }
}