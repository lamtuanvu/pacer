#![allow(clippy::unwrap_used, clippy::expect_used)]
use super::*;
use std::collections::HashMap as Map;

fn strategy() -> Value {
    json!({
        "accounts": {"claude": {"name": "claude", "kind": "claude"}, "codex": {"name": "codex", "kind": "codex"}},
        "providers": {"claude-code": {}, "codex": {}, "codex@box": {}},
        "runners": {
            "claude-code": {"id": "claude-code", "agent": "claude-code", "account": "claude"},
            "codex": {"id": "codex", "agent": "codex", "account": "codex"},
            "codex@box": {"id": "codex@box", "agent": "codex", "account": "codex", "host": "box"},
            "agy": {"id": "agy", "agent": "agy", "account": "codex"}},
        "runnerAliases": {},
    })
}

fn setup(dir: &Path, stub_version: &str) -> Ctx {
    let bin = dir.join("bin");
    std::fs::create_dir_all(&bin).expect("bin");
    for name in ["claude", "codex"] {
        let path = bin.join(name);
        std::fs::write(&path, format!("#!/bin/sh\necho {stub_version}\n")).expect("stub");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    }
    let env = Map::from([("PATH".to_owned(), bin.display().to_string())]);
    Ctx::with(dir.into(), dir.join(".pacer"), env, 100.0)
}

/// The certificate rows of the sandbox's task database, as a read-only store would give them.
fn store(ctx: &Ctx) -> impl Fn(&str) -> Option<(String, f64)> {
    let path = ctx.pacer_home.join("state").join("tasks.db");
    move |key| {
        let db = rusqlite::Connection::open_with_flags(
            &path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .ok()?;
        db.query_row(
            "SELECT fingerprint, expires FROM enforcement_certificates WHERE target=?",
            [key],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, f64>(1)?)),
        )
        .ok()
    }
}

#[test]
fn versions_parse_like_the_regular_expression() {
    assert_eq!(
        parse_version("claude 2.1.281 (Claude Code)").as_deref(),
        Some("2.1.281")
    );
    assert_eq!(
        parse_version("v1.2-beta3 rest").as_deref(),
        Some("1.2-beta3")
    );
    assert_eq!(
        parse_version("build 7 then 3.4.5.6.7").as_deref(),
        Some("3.4.5.6")
    );
    assert_eq!(parse_version("no digits"), None);
    assert_eq!(parse_version("only 12"), None);
}

#[test]
fn the_refusals_come_in_target_order() {
    let dir = tempfile::tempdir().expect("dir");
    let ctx = setup(dir.path(), "1.0.0");
    let repo = dir.path().join("repo");
    let s = strategy();
    let st = store(&ctx);
    let why = |id: &str, how| exclusion(&ctx, &s, id, &repo, &st, how).0;
    assert_eq!(
        why("codex@box", Version::Probe).as_deref(),
        Some("Strict native control requires a local executor")
    );
    assert_eq!(
        why("agy", Version::Probe).as_deref(),
        Some("Strict native control requires a local executor")
    );
    let mut no_provider = s.clone();
    no_provider["providers"] = json!({});
    assert_eq!(
        exclusion(&ctx, &no_provider, "codex", &repo, &st, Version::Probe)
            .0
            .as_deref(),
        Some("Strict native control requires a local executor")
    );
    let mut s2 = s.clone();
    s2["providers"]["agy"] = json!({});
    assert_eq!(
        exclusion(&ctx, &s2, "agy", &repo, &st, Version::Probe)
            .0
            .as_deref(),
        Some("No native control adapter for agy")
    );
    let empty = Ctx::with(dir.path().into(), ctx.pacer_home.clone(), Map::new(), 100.0);
    assert_eq!(
        exclusion(&empty, &s, "claude-code", &repo, &st, Version::Probe)
            .0
            .as_deref(),
        Some("Executor claude-code is not installed")
    );
}

#[test]
fn codex_is_unsupported_and_claude_is_unverified_until_certified() {
    let dir = tempfile::tempdir().expect("dir");
    let ctx = setup(dir.path(), "2.0.1");
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(&repo).expect("repo");
    let s = strategy();
    let st = store(&ctx);
    let (reason, unverified) = exclusion(&ctx, &s, "codex", &repo, &st, Version::Probe);
    assert!(reason.is_some_and(|r| r.contains("Codex tool-result observation")));
    assert_eq!(unverified, None);
    let (reason, _) = exclusion(&ctx, &s, "claude-code", &repo, &st, Version::Probe);
    assert_eq!(
        reason.as_deref(),
        Some("Native subagent control has not been verified")
    );
    // The probe filled the cache: the cached form now reads the same.
    let (reason, unverified) = exclusion(&ctx, &s, "claude-code", &repo, &st, Version::CachedOnly);
    assert_eq!(
        reason.as_deref(),
        Some("Native subagent control has not been verified")
    );
    assert_eq!(unverified, None);
}

#[test]
fn an_unchecked_cli_is_unverified_in_the_cached_form() {
    let dir = tempfile::tempdir().expect("dir");
    let ctx = setup(dir.path(), "3.1.4");
    let repo = dir.path().join("repo");
    let st = store(&ctx);
    let (reason, unverified) = exclusion(
        &ctx,
        &strategy(),
        "claude-code",
        &repo,
        &st,
        Version::CachedOnly,
    );
    assert_eq!((reason, unverified.as_deref()), (None, Some("claude-code")));
    let broken = setup(dir.path(), "nothing");
    let (reason, _) = exclusion(
        &broken,
        &strategy(),
        "claude-code",
        &repo,
        &st,
        Version::Probe,
    );
    assert_eq!(
        reason.as_deref(),
        Some("Could not verify claude-code version")
    );
}

#[test]
fn a_stored_certificate_counts_only_while_unexpired_and_unchanged() {
    let dir = tempfile::tempdir().expect("dir");
    let ctx = setup(dir.path(), "4.0.0");
    let repo = dir.path().join("repo");
    let s = strategy();
    let target = local_target(&ctx, &s, "claude-code", &repo).expect("target");
    let mut tasks = pacer_store::TaskStore::open(&ctx.pacer_home).expect("tasks");
    let conn = tasks.connection().expect("connection");
    conn.execute_batch("CREATE TABLE IF NOT EXISTS enforcement_certificates(target TEXT PRIMARY KEY, fingerprint TEXT, probed_at REAL, expires REAL, evidence TEXT)").expect("table");
    let put = |fp: &str, expires: f64| {
        conn.execute(
            "INSERT OR REPLACE INTO enforcement_certificates VALUES(?,?,?,?,?)",
            rusqlite::params![certificate_key(&target), fp, 1.0, expires, "{}"],
        )
        .expect("row");
    };
    let ask = || exclusion(&ctx, &s, "claude-code", &repo, &store(&ctx), Version::Probe).0;
    put(&fingerprint(&target, "4.0.0"), 200.0);
    assert_eq!(ask(), None);
    put(&fingerprint(&target, "4.0.0"), 50.0);
    assert_eq!(
        ask().as_deref(),
        Some("Native subagent control verification expired")
    );
    put("other", 200.0);
    assert_eq!(
        ask().as_deref(),
        Some("Executor or native control configuration changed")
    );
    std::fs::create_dir_all(repo.join(".claude")).expect("dir");
    std::fs::write(repo.join(".claude/settings.json"), "{}").expect("settings");
    assert_eq!(
        ask().as_deref(),
        Some("Project-level native control overrides need an exact-environment canary")
    );
}

#[test]
fn readiness_is_read_from_stored_state_and_never_spawns_a_probe() {
    let dir = tempfile::tempdir().expect("dir");
    let ctx = setup(dir.path(), "4.0.0");
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(&repo).expect("repo");
    let s = strategy();
    let none = |_: &str| None;
    let miss = |code, detail: &str| Readiness::Missed {
        code,
        detail: detail.to_owned(),
    };
    // No stored row and no cached version: not verified. Codex cannot be certified at all.
    assert_eq!(
        readiness(&ctx, &s, "claude-code", &repo, &none),
        miss(
            "unverified",
            "Native subagent control has not been verified"
        )
    );
    assert!(matches!(
        readiness(&ctx, &s, "codex", &repo, &none),
        Readiness::Missed {
            code: "unsupported",
            ..
        }
    ));
    assert!(matches!(
        readiness(&ctx, &s, "nope", &repo, &none),
        Readiness::Missed {
            code: "unavailable",
            ..
        }
    ));
    // A stored row counts while it has not expired, and an expired one does not.
    let live = |_: &str| Some(("fp".to_owned(), 200.0));
    assert_eq!(
        readiness(&ctx, &s, "claude-code", &repo, &live),
        Readiness::Ready
    );
    let old = |_: &str| Some(("fp".to_owned(), 50.0));
    assert_eq!(
        readiness(&ctx, &s, "claude-code", &repo, &old),
        miss("unverified", "Native subagent control verification expired")
    );
}

#[test]
fn a_version_probe_gets_no_endpoint_key_and_no_pacer_credential() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let binary = dir.path().join("claude");
    let script = "#!/bin/sh\n[ -z \"$PACER_KEY_OTHER$PACER_AUTH_TOKEN\" ] || exit 1\n[ \"$OWN_LOGIN\" = kept ] || exit 1\necho 'Claude Code 2.0.1'\n";
    std::fs::write(&binary, script).unwrap();
    std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755)).unwrap();
    let env = [
        ("PATH", "/usr/bin:/bin"),
        ("OWN_LOGIN", "kept"),
        ("PACER_KEY_OTHER", "sk-other"),
        ("PACER_AUTH_TOKEN", "bearer"),
    ];
    let env = env.map(|(k, v)| (k.to_owned(), v.to_owned())).into();
    let home = dir.path().to_path_buf();
    let ctx = Ctx::with(home.clone(), home, env, 1.0);
    assert_eq!(run_version(&ctx, &binary).as_deref(), Some("2.0.1"));
}
