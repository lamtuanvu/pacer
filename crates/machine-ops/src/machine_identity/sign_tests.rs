#![allow(clippy::unwrap_used)]
use super::*;
use std::sync::Mutex as StdMutex;

struct NoKeychain;
impl Security for NoKeychain {
    fn run(&self, _: &[&str], _: Option<&str>) -> (i32, String) {
        (127, String::new())
    }
}

fn file_env() -> Env<'static> {
    Env {
        keychain: false,
        security: &NoKeychain,
    }
}

fn ctx_at(home: &Path) -> Ctx {
    Ctx::with(
        home.into(),
        home.join(".pacer"),
        Default::default(),
        1_700_000_000.0,
    )
}

fn meta_text(ctx: &Ctx) -> String {
    fs::read_to_string(meta_path(ctx)).unwrap()
}

fn audit_lines(ctx: &Ctx) -> Vec<Value> {
    fs::read_to_string(audit_path(ctx))
        .unwrap_or_default()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

#[test]
fn signature_verifies_only_for_its_machine_plugin_purpose_and_payload() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = ctx_at(dir.path());
    let signed = sign(&ctx, &file_env(), "pairing", "hello-world", b"data").unwrap();
    let id = machine_get(&ctx, &file_env()).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(signed.machine_id, id);
    let ok = |plugin: &str, purpose: &str, payload: &[u8]| {
        verify_from(&id, plugin, purpose, payload, &signed.signature)
    };
    assert!(ok("pairing", "hello-world", b"data"));
    assert!(!ok("other", "hello-world", b"data"));
    assert!(!ok("pairing", "hello-there", b"data"));
    assert!(!ok("pairing", "hello-world", b"dat"));
    assert!(!verify_from(
        "short",
        "pairing",
        "hello-world",
        b"data",
        &signed.signature
    ));
    let line = &audit_lines(&ctx)[0];
    assert_eq!(line["outcome"], "signed");
    assert_eq!(line["pluginId"], "pairing");
    assert_eq!(line["machineId"], id.as_str());
    assert_eq!(line["sha256"], sha256_hex(b"data").as_str());
    assert!(
        !fs::read_to_string(audit_path(&ctx))
            .unwrap()
            .contains("data\"")
    );
}

#[test]
fn bad_purposes_and_transport_payloads_are_refused_and_audited() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = ctx_at(dir.path());
    for purpose in ["", "a", "Upper", "-lead", "has space", &"a".repeat(65)] {
        let e = sign(&ctx, &file_env(), "plug", purpose, b"x").unwrap_err();
        assert_eq!(e.code, Code::InvalidInput, "{purpose}");
    }
    assert!(sign(&ctx, &file_env(), "plug", "transport-key", b"short").is_err());
    let lines = audit_lines(&ctx);
    assert_eq!(lines.len(), 7);
    assert!(lines.iter().all(|l| l["outcome"] == "refused"));
    assert_eq!(lines[6]["reason"], "invalid transport-key payload");
    // A refusal never creates the identity.
    assert!(!meta_path(&ctx).exists());
}

#[test]
fn transport_key_signature_records_the_key_and_rotation_clears_it() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = ctx_at(dir.path());
    let payload = transport_key_payload(&[7u8; 32]).unwrap();
    sign(&ctx, &file_env(), "pairing", "transport-key", &payload).unwrap();
    assert_eq!(
        current_transport_key(&ctx, "pairing").unwrap(),
        Some(base32(&[7u8; 32]))
    );
    assert_eq!(current_transport_key(&ctx, "nobody").unwrap(), None);
    rotate(&ctx, &file_env()).unwrap();
    assert_eq!(current_transport_key(&ctx, "pairing").unwrap(), None);
    assert!(transport_key_payload(&[0u8; 31]).is_err());
}

#[test]
fn after_a_rotation_only_the_new_key_signs() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = ctx_at(dir.path());
    let before = sign(&ctx, &file_env(), "plug", "check-it", b"m").unwrap();
    let r = rotate(&ctx, &file_env()).unwrap();
    let (old, new) = (r["oldId"].as_str().unwrap(), r["newId"].as_str().unwrap());
    assert_eq!(before.machine_id, old);
    let after = sign(&ctx, &file_env(), "plug", "check-it", b"m").unwrap();
    assert_eq!(after.machine_id, new);
    assert!(verify_from(new, "plug", "check-it", b"m", &after.signature));
    assert!(!verify_from(
        old,
        "plug",
        "check-it",
        b"m",
        &after.signature
    ));
    assert!(verify_from(
        old,
        "plug",
        "check-it",
        b"m",
        &before.signature
    ));
}

#[test]
fn refusals_beyond_ten_a_minute_collapse_into_one_suppressed_line() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = ctx_at(dir.path());
    for _ in 0..15 {
        let _ = sign(&ctx, &file_env(), "noisy", "X", b"x");
    }
    let lines = audit_lines(&ctx);
    assert_eq!(lines.len(), 11);
    assert_eq!(lines[10]["outcome"], "suppressed");
}

#[test]
fn concurrent_rotations_at_the_audit_limit_move_one_generation_and_lose_no_line() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = ctx_at(dir.path());
    machine_get(&ctx, &file_env()).unwrap();
    let path = audit_path(&ctx);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let seed =
        "{\"at\":1,\"pluginId\":\"seed\",\"purpose\":\"seed-line\",\"outcome\":\"signed\"}\n";
    let count = (AUDIT_MAX_BYTES as usize / seed.len()) + 1;
    fs::write(&path, seed.repeat(count)).unwrap();
    let handles: Vec<_> = (0..2)
        .map(|_| {
            let ctx = ctx.clone();
            std::thread::spawn(move || rotate(&ctx, &file_env()).unwrap())
        })
        .collect();
    for h in handles {
        h.join().unwrap();
    }
    let moved = fs::read_to_string(format!("{}.1", path.display())).unwrap();
    assert_eq!(moved.lines().count(), count);
    let current = audit_lines(&ctx);
    assert_eq!(current.len(), 2);
    assert!(current.iter().all(|l| l["purpose"] == "rotate"));
}

/// Records every argv it is given and keeps items like the real tool.
#[derive(Default)]
struct Recording {
    argv: StdMutex<Vec<Vec<String>>>,
    items: StdMutex<HashMap<String, Vec<u8>>>,
}

impl Security for Recording {
    fn run(&self, args: &[&str], stdin: Option<&str>) -> (i32, String) {
        self.argv
            .lock()
            .unwrap()
            .push(args.iter().map(|a| (*a).to_owned()).collect());
        let words: Vec<&str> = stdin.unwrap_or("").trim_end().split(' ').collect();
        let find = |w: &[&str], flag: &str| {
            w.iter()
                .position(|a| *a == flag)
                .and_then(|i| w.get(i + 1))
                .map(|s| (*s).to_owned())
                .unwrap_or_default()
        };
        if args == ["-i"] {
            self.items
                .lock()
                .unwrap()
                .insert(find(&words, "-a"), hex::decode(find(&words, "-X")).unwrap());
            return (0, String::new());
        }
        let account = find(args, "-a");
        let mut items = self.items.lock().unwrap();
        match args[0] {
            "find-generic-password" => items.get(&account).map_or((44, String::new()), |v| {
                if v.iter().all(|b| (0x20..0x7f).contains(b)) {
                    (0, format!("{}\n", String::from_utf8_lossy(v)))
                } else {
                    (0, format!("{}\n", hex::encode(v)))
                }
            }),
            _ => (
                i32::from(items.remove(&account).is_none()) * 44,
                String::new(),
            ),
        }
    }
}

#[test]
fn no_secret_value_appears_in_any_security_argv() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = ctx_at(dir.path());
    let fake = Recording::default();
    let env = Env {
        keychain: true,
        security: &fake,
    };
    machine_get(&ctx, &env).unwrap();
    sign(&ctx, &env, "plug", "check-it", b"m").unwrap();
    rotate(&ctx, &env).unwrap();
    machine_set(&ctx, &env, "renamed", 2).unwrap();
    let argv = fake.argv.lock().unwrap();
    assert!(argv.iter().any(|a| a == &["-i"]), "writes use stdin");
    let seen: Vec<u8> = argv.iter().flatten().flat_map(|s| s.bytes()).collect();
    let seen = String::from_utf8_lossy(&seen).into_owned();
    let items = fake.items.lock().unwrap();
    assert!(!items.is_empty());
    for value in items.values() {
        for needle in [
            hex::encode(value),
            String::from_utf8_lossy(value).into_owned(),
        ] {
            assert!(
                needle.len() < 16 || !seen.contains(&needle),
                "secret in argv"
            );
        }
    }
    assert!(
        !argv.iter().any(|a| a.iter().any(|w| w == "-X")),
        "no -X on argv"
    );
}

#[test]
fn a_copied_home_cannot_sign_until_it_rotates() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = ctx_at(dir.path());
    machine_get(&ctx, &file_env()).unwrap();
    let mut meta = read_meta(&ctx).unwrap().unwrap();
    meta.insert("cloneDetected".into(), Value::Bool(true));
    write_meta(&ctx, &meta).unwrap();
    clear_cache();
    assert_eq!(
        machine_get(&ctx, &file_env()).unwrap()["cloneSuspected"],
        true
    );
    let e = sign(&ctx, &file_env(), "plug", "check-it", b"m").unwrap_err();
    assert_eq!(e.code, Code::InvalidInput);
    assert!(e.message.contains("copied") && e.message.contains("machine.rotate"));
    let lines = audit_lines(&ctx);
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0]["outcome"], "refused");
    assert_eq!(lines[0]["reason"], "home looks copied");
    let before_id = machine_get(&ctx, &file_env()).unwrap()["id"].clone();
    rotate(&ctx, &file_env()).unwrap();
    let after = machine_get(&ctx, &file_env()).unwrap();
    assert_eq!(after["cloneSuspected"], false);
    assert_ne!(after["id"], before_id);
    // No succession statement from the copied key.
    assert!(after.get("rotatedFrom").is_none() && after.get("rotationSignature").is_none());
    assert!(!meta_text(&ctx).contains("lastRotation") && !meta_text(&ctx).contains("rotatedFrom"));
    assert_eq!(audit_lines(&ctx).len(), 1, "rotation signed nothing");
    assert!(sign(&ctx, &file_env(), "plug", "check-it", b"m").is_ok());
}

#[test]
fn a_plugin_cannot_sign_as_the_host_or_with_a_malformed_id() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = ctx_at(dir.path());
    machine_get(&ctx, &file_env()).unwrap();
    let id = machine_get(&ctx, &file_env()).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    // A forged rotation statement for the host.
    let forged = format!("{id}\0{}", "a".repeat(52)).into_bytes();
    let e = sign(&ctx, &file_env(), "pacer", "rotate", &forged).unwrap_err();
    assert_eq!(e.code, Code::InvalidInput);
    // An id with a NUL would shift the domain separation.
    for bad in ["a\0b", "A", "x", "-ab", "", &"a".repeat(65)] {
        assert!(sign(&ctx, &file_env(), bad, "cc", b"P").is_err(), "{bad:?}");
    }
    let lines = audit_lines(&ctx);
    assert_eq!(lines.len(), 7);
    assert!(lines.iter().all(|l| l["outcome"] == "refused"));
    assert_eq!(lines[0]["reason"], "reserved plugin id");
    assert_eq!(lines[1]["reason"], "invalid plugin id");
    assert!(sign(&ctx, &file_env(), "pairing", "rotate", &forged).is_ok());
}

#[test]
fn audited_purposes_are_capped() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = ctx_at(dir.path());
    let long = "X".repeat(100_000);
    let _ = sign(&ctx, &file_env(), "p1", &long, b"x");
    assert!(fs::metadata(audit_path(&ctx)).unwrap().len() < 1000);
    assert_eq!(audit_lines(&ctx)[0]["purpose"].as_str().unwrap().len(), 64);
}

#[test]
fn concurrent_refusals_at_the_audit_limit_move_one_generation_and_lose_no_line() {
    for _ in 0..5 {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ctx_at(dir.path());
        let path = audit_path(&ctx);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let seed =
            "{\"at\":1,\"pluginId\":\"seed\",\"purpose\":\"seed-line\",\"outcome\":\"signed\"}\n";
        let count = (AUDIT_MAX_BYTES as usize / seed.len()) + 1;
        fs::write(&path, seed.repeat(count)).unwrap();
        let gate = std::sync::Arc::new(std::sync::Barrier::new(8));
        let handles: Vec<_> = (0..8)
            .map(|i| {
                let (ctx, gate) = (ctx.clone(), gate.clone());
                std::thread::spawn(move || {
                    gate.wait();
                    let _ = sign(&ctx, &file_env(), &format!("plug-{i}"), "BAD", b"x");
                })
            })
            .collect();
        for h in handles {
            h.join().unwrap();
        }
        let moved = fs::read_to_string(format!("{}.1", path.display())).unwrap();
        assert_eq!(moved.lines().count(), count);
        assert_eq!(audit_lines(&ctx).len(), 8);
    }
}
