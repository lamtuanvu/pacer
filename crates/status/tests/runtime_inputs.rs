#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Native status inputs, exercised through `compute_status` and a real
//! `StatusRuntime` rather than by handing a profile or a login PATH in:
//! the activity profile (`$PACER_HOME/activity.json`, `src/pace/activity.ts`)
//! and the login-shell PATH (`src/exec/login-env.ts`) that decides
//! `providers[].installed`. The login shell is a temp script; the user's real
//! shell is never run.

use pacer_foundation::Ctx;
use pacer_plugin_ops::{extension::EntriesFuture, public::Entry};
use pacer_status::{
    activity::ActivityRebuilds,
    compute::{StatusOptions, StatusRuntime, compute_status},
    login_path::LoginPaths,
    usage::{NativeUsage, PluginDoor},
};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    sync::Arc,
};

const NOW: f64 = 1_790_000_000.0;
const STRATEGY: &str = "planner: claude-code\naccounts:\n  claude: {kind: claude}\nrunners:\n  claude-code: {}\npacing: {policy: priority, order: [claude-code]}\n";

struct FakeDoor;
struct FakeCalls;

impl PluginDoor for FakeDoor {
    fn calls(&self) -> Box<dyn pacer_plugin_ops::extension::ExtensionCalls + '_> {
        Box::new(FakeCalls)
    }
}

impl pacer_plugin_ops::extension::ExtensionCalls for FakeCalls {
    fn entries<'a>(&'a mut self, _: &'a Ctx) -> EntriesFuture<'a> {
        let entry = Entry {
            id: "pacer-usage".to_string(),
            manifest: Some(json!({"contributes": {"usage": {
                "providers": ["claude-code", "codex", "arkcli", "metered"]
            }}})),
            bundled: true,
            off_by_default: false,
            grant: json!({}),
            state: "ready".to_string(),
            error: None,
            pid: None,
            served: vec![],
            protocol: None,
            restarts: 0,
        };
        Box::pin(async move { Ok(vec![entry]) })
    }

    fn call<'a>(
        &'a mut self,
        _: &'a Ctx,
        _: &'a str,
        _: &'a str,
        _: Value,
    ) -> pacer_foundation::api::OpFuture<'a> {
        let reading = json!({
            "windows": [{"lengthS": 604_800, "usedPct": 20, "resetsAt": NOW + 3.0 * 86400.0}],
            "capturedAt": NOW,
            "stale": false,
            "source": "claude-code",
        });
        Box::pin(async move { Ok(json!({"reading": reading})) })
    }
}

struct Fixture {
    home: tempfile::TempDir,
    rt: StatusRuntime,
}

fn fixture() -> Fixture {
    let door = Arc::new(FakeDoor);
    Fixture {
        home: tempfile::tempdir().unwrap(),
        rt: StatusRuntime {
            usage: NativeUsage::new(door.clone()),
            door,
            login: LoginPaths::new(),
            activity: ActivityRebuilds::new(),
        },
    }
}

impl Fixture {
    fn pacer(&self) -> PathBuf {
        self.home.path().join(".pacer")
    }

    fn ctx(&self, extra: &[(&str, &str)]) -> Ctx {
        let mut env = HashMap::from([
            (
                "HOME".to_string(),
                self.home.path().to_string_lossy().into_owned(),
            ),
            ("PATH".to_string(), "/usr/bin:/bin".to_string()),
            ("TZ".to_string(), "UTC".to_string()),
            ("PACER_LOGIN_ENV".to_string(), "off".to_string()),
        ]);
        for (k, v) in extra {
            env.insert((*k).to_string(), (*v).to_string());
        }
        Ctx::with(self.home.path().to_path_buf(), self.pacer(), env, NOW)
    }

    async fn status(&self, ctx: &Ctx, opts: &StatusOptions<'_>) -> Value {
        let strategy = pacer_config::strategy::parse_strategy(
            STRATEGY,
            &self.pacer().join("strategy.yaml"),
            "default",
        )
        .unwrap();
        compute_status(ctx, &strategy, opts, &self.rt)
            .await
            .unwrap()
    }

    fn write_profile(&self, profile: &Value) {
        std::fs::create_dir_all(self.pacer()).unwrap();
        std::fs::write(self.pacer().join("activity.json"), profile.to_string()).unwrap();
    }
}

/// A 168-bin profile, built a few hours ago, active only on weekday mornings:
/// a non-calendar profile.
fn valid_profile(built_at: f64) -> Value {
    let bins: Vec<u32> = (0..168).map(|i| u32::from(i % 24 == 9)).collect();
    let active: Vec<bool> = bins.iter().map(|b| *b > 0).collect();
    json!({"builtAt": built_at, "days": 20, "bins": bins, "active": active})
}

fn pace_fields(status: &Value) -> Value {
    json!({
        "calendarPace": status["calendarPace"],
        "accounts": status["accounts"].as_array().unwrap().iter()
            .map(|a| a["budget"].clone()).collect::<Vec<_>>(),
        "providers": status["providers"].as_array().unwrap().iter()
            .map(|p| p["pace"].clone()).collect::<Vec<_>>(),
    })
}

#[tokio::test]
async fn a_valid_activity_file_drives_the_pace_fields() {
    let f = fixture();
    let ctx = f.ctx(&[]);
    let calendar = f
        .status(
            &ctx,
            &StatusOptions {
                read_only: true,
                profile: Some(None),
                ..Default::default()
            },
        )
        .await;
    assert_eq!(calendar["calendarPace"], json!(true));

    f.write_profile(&valid_profile(NOW - 3600.0));
    let status = f
        .status(
            &ctx,
            &StatusOptions {
                read_only: true,
                ..Default::default()
            },
        )
        .await;
    assert_eq!(
        status["calendarPace"],
        json!(false),
        "profile was not loaded"
    );
    assert_ne!(pace_fields(&status), pace_fields(&calendar));
}

#[tokio::test]
async fn a_missing_activity_file_is_built_and_written_unless_read_only() {
    let f = fixture();
    let ctx = f.ctx(&[]);
    let path = f.pacer().join("activity.json");

    f.status(
        &ctx,
        &StatusOptions {
            read_only: true,
            ..Default::default()
        },
    )
    .await;
    assert!(
        !path.exists(),
        "a read-only status must not write the cache"
    );

    let status = f.status(&ctx, &StatusOptions::default()).await;
    assert_eq!(status["calendarPace"], json!(true), "no logs: calendar");
    let written: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(written["bins"].as_array().unwrap().len(), 168);
    assert_eq!(written["builtAt"].as_f64(), Some(NOW));
    assert_eq!(
        std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
}

#[tokio::test]
async fn an_invalid_activity_file_is_rejected_and_rebuilt() {
    let f = fixture();
    let ctx = f.ctx(&[]);
    // 167 bins: TypeScript requires exactly 168.
    let mut bad = valid_profile(NOW - 60.0);
    bad["bins"].as_array_mut().unwrap().pop();
    f.write_profile(&bad);
    let status = f.status(&ctx, &StatusOptions::default()).await;
    assert_eq!(status["calendarPace"], json!(true));
    let written: Value =
        serde_json::from_slice(&std::fs::read(f.pacer().join("activity.json")).unwrap()).unwrap();
    assert_eq!(written["bins"].as_array().unwrap().len(), 168);
    assert_eq!(written["builtAt"].as_f64(), Some(NOW));

    // `active` must be an array.
    let mut bad = valid_profile(NOW - 60.0);
    bad["active"] = json!("yes");
    f.write_profile(&bad);
    let status = f
        .status(
            &ctx,
            &StatusOptions {
                read_only: true,
                ..Default::default()
            },
        )
        .await;
    assert_eq!(status["calendarPace"], json!(true));
}

#[tokio::test]
async fn a_stale_profile_is_served_and_rebuilt_in_the_background() {
    let f = fixture();
    let ctx = f.ctx(&[]);
    f.write_profile(&valid_profile(NOW - 2.0 * 86400.0));
    let status = f.status(&ctx, &StatusOptions::default()).await;
    assert_eq!(
        status["calendarPace"],
        json!(false),
        "the stale profile is served"
    );
    let path = f.pacer().join("activity.json");
    let mut rebuilt = false;
    for _ in 0..200 {
        let written: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        if written["builtAt"].as_f64() == Some(NOW) {
            rebuilt = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(rebuilt, "the background rebuild never wrote activity.json");
    // The rebuild released its lock.
    for _ in 0..100 {
        if !f.pacer().join("activity.lock").exists() {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    panic!("activity.lock was not released");
}

#[tokio::test]
async fn a_stale_profile_is_left_alone_when_read_only() {
    let f = fixture();
    let ctx = f.ctx(&[]);
    let stale = valid_profile(NOW - 2.0 * 86400.0);
    f.write_profile(&stale);
    f.status(
        &ctx,
        &StatusOptions {
            read_only: true,
            ..Default::default()
        },
    )
    .await;
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    let written: Value =
        serde_json::from_slice(&std::fs::read(f.pacer().join("activity.json")).unwrap()).unwrap();
    assert_eq!(written, stale);
    assert!(!f.pacer().join("activity.lock").exists());
}

/// A fake login shell: `-l -i -c COMMAND` runs COMMAND with PATH replaced.
fn fake_login_shell(dir: &Path, login_path: &str, exit_early: bool) -> PathBuf {
    let path = dir.join("fakeshell");
    let body = if exit_early {
        "#!/bin/sh\nexit 3\n".to_string()
    } else {
        format!(
            "#!/bin/sh\nPATH='{login_path}:/usr/bin:/bin'\nexport PATH\nprev=\"\"\nfor a in \"$@\"; do\n  if [ \"$prev\" = \"-c\" ]; then exec sh -c \"$a\"; fi\n  prev=\"$a\"\ndone\n"
        )
    };
    std::fs::write(&path, body).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

fn executable(dir: &Path, name: &str) {
    std::fs::create_dir_all(dir).unwrap();
    let file = dir.join(name);
    std::fs::write(&file, "#!/bin/sh\n").unwrap();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
}

fn installed(status: &Value) -> bool {
    status["providers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["id"] == json!("claude-code"))
        .unwrap()["installed"]
        .as_bool()
        .unwrap()
}

#[tokio::test]
async fn a_binary_only_on_the_login_path_is_installed_once_the_login_path_is_warm() {
    let f = fixture();
    let bin = f.home.path().join("loginbin");
    executable(&bin, "claude");
    let shell = fake_login_shell(f.home.path(), &bin.to_string_lossy(), false);
    let ctx = f.ctx(&[
        ("SHELL", &shell.to_string_lossy()),
        ("PACER_LOGIN_ENV", "on"),
    ]);
    let opts = StatusOptions {
        read_only: true,
        profile: Some(None),
        ..Default::default()
    };
    // Status never waits on a shell: before the warm-up it uses the service PATH.
    assert!(!installed(&f.status(&ctx, &opts).await));
    f.rt.login.warm(&ctx.env, &ctx.home).await;
    assert!(installed(&f.status(&ctx, &opts).await));
    // `servicePath` ignores the login PATH, as in TypeScript.
    let service = StatusOptions {
        service_path: true,
        ..opts
    };
    assert!(!installed(&f.status(&ctx, &service).await));
}

#[tokio::test]
async fn a_failed_login_lookup_falls_back_to_the_service_path() {
    let f = fixture();
    let bin = f.home.path().join("servicebin");
    executable(&bin, "claude");
    let shell = fake_login_shell(f.home.path(), "/nonexistent", true);
    let service_path = format!("{}:/usr/bin:/bin", bin.to_string_lossy());
    let ctx = f.ctx(&[
        ("SHELL", &shell.to_string_lossy()),
        ("PACER_LOGIN_ENV", "on"),
        ("PATH", &service_path),
    ]);
    f.rt.login.warm(&ctx.env, &ctx.home).await;
    let status = f
        .status(
            &ctx,
            &StatusOptions {
                read_only: true,
                profile: Some(None),
                ..Default::default()
            },
        )
        .await;
    assert!(installed(&status), "fell back to the service PATH");
}

#[tokio::test]
async fn an_empty_active_list_is_a_valid_profile_like_typescript() {
    let f = fixture();
    let ctx = f.ctx(&[]);
    let mut profile = valid_profile(NOW - 60.0);
    profile["active"] = json!([]);
    f.write_profile(&profile);
    let before = std::fs::read(f.pacer().join("activity.json")).unwrap();
    f.status(&ctx, &StatusOptions::default()).await;
    // Valid and fresh: served as is, not rebuilt over.
    assert_eq!(
        std::fs::read(f.pacer().join("activity.json")).unwrap(),
        before
    );
}
