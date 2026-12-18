//! S2.5: native `account.add`, `account.edit`, `account.adopt` and `account.remove` over temp
//! homes. Agents and the Keychain tool are scripts first on `PATH`; no real agent, Keychain or
//! network is reachable.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::result_large_err)]

use pacer_account_ops::{
    account_add, account_add_with_parts, account_adopt, account_edit, account_remove,
    account_stays_forwarded,
};
use pacer_foundation::{
    Ctx,
    api::{Code, OpFuture},
};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
};

const KEY: &str = "sk-live-0123456789abcdefSECRET";
const BASE: &str = "planner: claude-code\naccounts:\n  claude: {kind: claude, usage: quota}\nrunners:\n  claude-code: {}\n";
const MODELS: &str = r#"[{"id": "m1", "context": 1000, "output": 100, "tools": true}]"#;

struct Fx {
    dir: tempfile::TempDir,
    ctx: Ctx,
}

impl Fx {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let bin = dir.path().join("bin");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&bin).unwrap();
        let mut env = HashMap::new();
        env.insert("PATH".into(), format!("{}:/usr/bin:/bin", bin.display()));
        env.insert("HOME".into(), home.display().to_string());
        env.insert("PACER_LOGIN_ENV".into(), "off".into());
        let ctx = Ctx::with(home, dir.path().join("pacer"), env, 1_000.0);
        std::fs::create_dir_all(&ctx.pacer_home).unwrap();
        std::fs::write(ctx.pacer_home.join("strategy.yaml"), BASE).unwrap();
        Self { dir, ctx }
    }

    fn strategy(&self) -> String {
        std::fs::read_to_string(self.ctx.pacer_home.join("strategy.yaml")).unwrap()
    }

    fn script(&self, name: &str, body: &str) {
        let path = self.dir.path().join("bin").join(name);
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn mode(path: &Path) -> u32 {
        std::fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    /// The list parts of the strategy as it is when the reply row is composed.
    fn parts(&self) -> OpFuture<'_> {
        Box::pin(async move {
            let path = self.ctx.pacer_home.join("strategy.yaml");
            let text = std::fs::read_to_string(&path).unwrap();
            let s = pacer_config::strategy::load_strategy(&self.ctx.pacer_home).unwrap();
            let accounts: Vec<Value> = s["accounts"]
                .as_object()
                .unwrap()
                .keys()
                .map(|name| {
                    json!({
                "name": name, "signedIn": null, "usageReading": {"windows": []},
                "diagnostics": {"readings": []}, "endpoint": {}})
                })
                .collect();
            Ok(
                json!({"strategy": {"path": path.display().to_string(), "name": "default", "text": text},
                "accounts": accounts}),
            )
        })
    }

    async fn add(&self, params: Value) -> Result<Value, pacer_foundation::api::CoreError> {
        account_add_with_parts(&self.ctx, params, self.parts()).await
    }
}

fn endpoint(name: &str, extra: Value) -> Value {
    let mut p = json!({"name": name, "kind": "endpoint", "base_url": "http://127.0.0.1:9/v1",
        "usage": "unmetered", "models": serde_json::from_str::<Value>(MODELS).unwrap()});
    for (k, v) in extra.as_object().unwrap() {
        p[k] = v.clone();
    }
    p
}

#[tokio::test]
async fn a_codex_add_makes_a_private_home_and_replies_with_its_list_row() {
    let fx = Fx::new();
    let reply = fx
        .add(json!({"kind": "codex", "name": "work"}))
        .await
        .unwrap();
    let folder = fx.ctx.home.join(".codex-work");
    assert_eq!(Fx::mode(&folder), 0o700);
    assert_eq!(reply["account"]["name"], "work");
    assert_eq!(reply["account"]["kind"], "codex");
    assert_eq!(
        reply["account"]["folder"],
        json!(folder.display().to_string())
    );
    assert_eq!(reply["account"]["runners"], json!([]));
    assert!(fx.strategy().contains("work:"), "{}", fx.strategy());
    // An explicit home is expanded from `~` and made private too.
    fx.add(json!({"kind": "codex", "name": "two", "home": "~/custom/two"}))
        .await
        .unwrap();
    assert_eq!(Fx::mode(&fx.ctx.home.join("custom/two")), 0o700);
}

#[tokio::test]
async fn add_refuses_bad_names_duplicates_and_existing_homes_with_nothing_written() {
    let fx = Fx::new();
    let before = fx.strategy();
    for (params, message) in [
        (
            json!({"kind": "codex", "name": "Bad_Name"}),
            "account name must contain lowercase letters, digits and hyphens",
        ),
        (
            json!({"kind": "codex", "name": "claude"}),
            "account claude already exists",
        ),
    ] {
        let e = fx.add(params).await.unwrap_err();
        assert_eq!((e.code, e.message.as_str()), (Code::InvalidInput, message));
    }
    std::fs::create_dir_all(fx.ctx.home.join(".codex-taken")).unwrap();
    let e = fx
        .add(json!({"kind": "codex", "name": "taken"}))
        .await
        .unwrap_err();
    assert_eq!(
        e.message,
        "account home already exists; choose a new folder"
    );
    assert_eq!(fx.strategy(), before);
}

#[tokio::test]
async fn orca_inputs_are_refused_not_allowed_before_anything_else() {
    let fx = Fx::new();
    let before = fx.strategy();
    for params in [
        json!({"kind": "claude", "name": "o", "orca": "abc"}),
        json!({"kind": "codex", "name": "o", "source": "orca"}),
        json!({"orca": true}),
    ] {
        assert!(!account_stays_forwarded(&fx.ctx, "account.add", &params));
        let e = fx.add(params.clone()).await.unwrap_err();
        assert_eq!(
            (e.code, e.message.as_str()),
            (Code::NotAllowed, "orca not available in this build")
        );
        let e = account_add(&fx.ctx, params).await.unwrap_err();
        assert_eq!(e.code, Code::NotAllowed);
    }
    assert_eq!(fx.strategy(), before);
}

#[tokio::test]
async fn a_failed_folder_rolls_the_account_back_out_of_the_strategy() {
    let fx = Fx::new();
    // The parent is a file, so the folder cannot be made after the edit validated.
    std::fs::write(fx.ctx.home.join("blocker"), "x").unwrap();
    let before = fx.strategy();
    let e = fx
        .add(json!({"kind": "codex", "name": "half", "home": "~/blocker/home"}))
        .await
        .unwrap_err();
    assert_eq!(e.code, Code::InvalidInput);
    assert!(e.message.contains("mkdir"), "{}", e.message);
    assert!(!fx.strategy().contains("half"), "{}", fx.strategy());
    assert_eq!(fx.strategy(), before);
}

#[tokio::test]
async fn a_claude_add_wires_the_status_line_and_keeps_a_users_own() {
    let mut fx = Fx::new();
    fx.ctx
        .env
        .insert("PACER_BIN".into(), "/opt/pacer/bin/pacer".into());
    fx.add(json!({"kind": "claude", "name": "c2"}))
        .await
        .unwrap();
    let settings: Value = serde_json::from_str(
        &std::fs::read_to_string(fx.ctx.home.join(".claude-c2/settings.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(
        settings["statusLine"],
        json!({"type": "command", "command": "/opt/pacer/bin/pacer statusline"})
    );
    assert_eq!(
        Fx::mode(&fx.ctx.home.join(".claude-c2/settings.json")),
        0o600
    );
}

#[tokio::test]
async fn a_telemetry_failure_never_fails_the_add() {
    let mut fx = Fx::new();
    // No stable binary: the wiring is skipped and the add succeeds.
    fx.ctx
        .env
        .insert("PACER_BIN".into(), "/var/folders/x/pacer".into());
    fx.add(json!({"kind": "claude", "name": "c4"}))
        .await
        .unwrap();
    assert!(!fx.ctx.home.join(".claude-c4/settings.json").exists());
    assert!(fx.strategy().contains("c4:"));
}

#[tokio::test]
async fn remove_is_refused_while_a_runner_uses_the_account_and_changes_nothing() {
    let fx = Fx::new();
    let before = fx.strategy();
    let e = account_remove(&fx.ctx, json!({"name": "claude"}))
        .await
        .unwrap_err();
    assert_eq!(
        (e.code, e.message.as_str()),
        (Code::Conflict, "account claude is in use")
    );
    assert_eq!(fx.strategy(), before);
}

#[tokio::test]
async fn delete_home_never_touches_another_accounts_folder() {
    let fx = Fx::new();
    fx.add(json!({"kind": "codex", "name": "a"})).await.unwrap();
    let shared = fx.ctx.home.join(".codex-a");
    // `b` points at `a`'s folder; deleting `b`'s home must refuse.
    let text = fx.strategy().replace(
        "accounts:\n",
        &format!(
            "accounts:\n  b: {{kind: codex, home: {}}}\n",
            shared.display()
        ),
    );
    std::fs::write(fx.ctx.pacer_home.join("strategy.yaml"), text).unwrap();
    let e = account_remove(&fx.ctx, json!({"name": "b", "delete_home": true}))
        .await
        .unwrap_err();
    assert_eq!(
        e.message,
        "refusing to delete a protected or shared account home"
    );
    assert!(shared.is_dir() && fx.strategy().contains("  b:"));
    // Its own home, once nobody else shares it, goes with it; usage and evidence are retired.
    let own = fx.ctx.home.join(".codex-own");
    fx.add(json!({"kind": "codex", "name": "own"}))
        .await
        .unwrap();
    let s = pacer_config::strategy::load_strategy(&fx.ctx.pacer_home).unwrap();
    let identity = pacer_config::evidence::evidence_identity(&s["accounts"]["own"], &s["hosts"]);
    // The account's reading is the ledger's: it belongs to the folder that reported it and stays.
    let [own_owner] = <[_; 1]>::try_from(pacer_usage_ledger::account_owners(
        &fx.ctx,
        &s["accounts"]["own"],
        &s["hosts"],
    ))
    .unwrap();
    let reading = json!({"capturedAt": fx.ctx.now - 5.0, "source": "session-log", "windows": [
        {"name": "weekly", "usedPct": 10, "resetsAt": null, "lengthS": 604800, "paced": true}]});
    pacer_usage_ledger::write_ledger(
        &fx.ctx,
        false,
        own_owner.agent,
        &own_owner.owner,
        &reading,
        false,
    );
    let file =
        pacer_usage_ledger::ledger_path(&fx.ctx, own_owner.agent, &own_owner.owner.id).unwrap();
    assert!(file.is_file());
    let reply = account_remove(&fx.ctx, json!({"name": "own", "delete_home": true}))
        .await
        .unwrap();
    assert_eq!(reply["removed"], true);
    assert!(!own.exists(), "home is gone");
    assert!(file.is_file(), "the reading stays in the ledger");
    assert!(
        fx.ctx
            .pacer_home
            .join(format!("state/evidence/{identity}.json"))
            .is_file()
    );
    assert!(!fx.strategy().contains("own:"));
}

#[tokio::test]
async fn an_endpoint_key_lands_in_the_chosen_store_and_nowhere_else() {
    let fx = Fx::new();
    let params = endpoint(
        "ep",
        json!({"key_source": "file", "key": KEY, "test": false}),
    );
    assert!(!account_stays_forwarded(&fx.ctx, "account.add", &params));
    let reply = fx.add(params).await.unwrap();
    assert_eq!(reply["state"], "not_tested");
    assert_eq!(reply["account"]["connection"]["key"], "present");
    assert!(!reply.to_string().contains(KEY));
    let key = fx.ctx.pacer_home.join("secrets/ep.key");
    assert_eq!(std::fs::read_to_string(&key).unwrap(), KEY);
    assert_eq!(
        (Fx::mode(&key), Fx::mode(key.parent().unwrap())),
        (0o600, 0o700)
    );
    // The state document was reset and every other file is free of the key.
    assert!(
        std::fs::read_to_string(fx.ctx.pacer_home.join("endpoints/state.json"))
            .unwrap()
            .contains("not_tested")
    );
    for path in walk(&fx.ctx.pacer_home).into_iter().filter(|p| *p != key) {
        assert!(
            !String::from_utf8_lossy(&std::fs::read(&path).unwrap_or_default()).contains(KEY),
            "{}",
            path.display()
        );
    }
    // An edit with a new key replaces it and resets the state again.
    let reply = account_edit(
        &fx.ctx,
        json!({"name": "ep", "key": "sk-new-0123456789abcdefNEW"}),
    )
    .await
    .unwrap();
    assert_eq!(
        std::fs::read_to_string(&key).unwrap(),
        "sk-new-0123456789abcdefNEW"
    );
    assert_eq!(reply["state"], "not_tested");
}

#[tokio::test]
async fn a_keychain_key_goes_through_the_security_tool_on_path() {
    let fx = Fx::new();
    let store = fx.dir.path().join("kc");
    std::fs::create_dir_all(&store).unwrap();
    fx.script(
        "security",
        &format!(
            r#"D='{}'
case "$1" in
  -i) read line; hex="${{line##* -X }}"; printf %s "$hex" > "$D/item"; exit 0;;
  find-generic-password) [ -f "$D/item" ] || exit 44
    case " $* " in *" -w "*) xxd -r -p "$D/item"; echo;; esac; exit 0;;
  delete-generic-password) rm -f "$D/item"; exit 0;;
esac
exit 1"#,
            store.display()
        ),
    );
    let reply = fx
        .add(endpoint(
            "kc",
            json!({"key_source": "keychain", "key": KEY, "test": false}),
        ))
        .await
        .unwrap();
    assert_eq!(reply["account"]["connection"]["key"], "present");
    assert!(
        !std::fs::read_to_string(store.join("item"))
            .unwrap()
            .is_empty()
    );
    assert!(!fx.ctx.pacer_home.join("secrets/kc.key").exists());
    assert!(!reply.to_string().contains(KEY));
}

#[tokio::test]
async fn a_key_echoed_into_the_metadata_is_refused_before_anything_is_written() {
    let fx = Fx::new();
    let before = fx.strategy();
    let mut params = endpoint(
        "leak",
        json!({"key_source": "file", "key": KEY, "test": false}),
    );
    params["models"][0]["id"] = json!(KEY);
    let e = fx.add(params).await.unwrap_err();
    assert_eq!(e.message, "endpoint metadata contains credentials");
    assert!(!e.message.contains(KEY));
    assert_eq!(fx.strategy(), before);
    assert!(!fx.ctx.pacer_home.join("secrets/leak.key").exists());
}

#[tokio::test]
async fn a_missing_key_is_refused_without_a_write_and_never_echoes_the_supplied_key() {
    let fx = Fx::new();
    let e = fx
        .add(endpoint(
            "nokey",
            json!({"key_source": "file", "test": false}),
        ))
        .await
        .unwrap_err();
    assert_eq!(e.message, "endpoint key must not be empty");
    // No `security` tool on PATH: the keychain write fails with fixed text, the key stays out.
    let e = fx
        .add(endpoint(
            "kc",
            json!({"key_source": "keychain", "key": KEY, "test": false}),
        ))
        .await
        .unwrap_err();
    assert!(!e.message.contains(KEY), "{}", e.message);
    assert!(!fx.strategy().contains("kc:"));
}

#[tokio::test]
async fn test_true_runs_the_task_and_reports_its_state() {
    let fx = Fx::new();
    fx.script("opencode", "printf ok > hello.txt");
    let reply = fx
        .add(endpoint(
            "ep",
            json!({"key_source": "file", "key": KEY, "test": true}),
        ))
        .await
        .unwrap();
    assert_eq!(reply["state"], "ready");
    assert_eq!(reply["account"]["state"], "ready");
    assert!(!reply.to_string().contains(KEY));
    // An edit asks for the test explicitly; a failing agent is `not_working` with no key.
    fx.script("opencode", "echo \"denied $PACER_KEY_EP\" >&2\nexit 2");
    let reply = account_edit(&fx.ctx, json!({"name": "ep", "test": true}))
        .await
        .unwrap();
    assert_eq!(reply["state"], "not_working");
    assert!(!reply.to_string().contains(KEY));
    // Without `test`, an edit runs nothing and resets the state.
    let reply = account_edit(
        &fx.ctx,
        json!({"name": "ep", "usage": "metered", "weekly_tokens": 5000}),
    )
    .await
    .unwrap();
    assert_eq!(reply["state"], "not_tested");
}

#[tokio::test]
async fn adopt_takes_a_new_key_from_an_external_provider() {
    let fx = Fx::new();
    let cfg = fx.ctx.home.join(".config/opencode");
    std::fs::create_dir_all(&cfg).unwrap();
    std::fs::write(cfg.join("opencode.json"), r#"{"provider": {"ext": {"options": {"baseURL": "http://127.0.0.1:9/v1"}, "models": {"mx": {}}}}}"#).unwrap();
    let text = "planner: claude-code\naccounts:\n  claude: {kind: claude, usage: quota}\n  ext: {kind: endpoint, usage: unmetered, model: ext/mx}\nrunners:\n  claude-code: {}\n  \"opencode#ext\": {model: ext/mx}\n";
    std::fs::write(fx.ctx.pacer_home.join("strategy.yaml"), text).unwrap();
    let params = json!({"name": "ext", "key_source": "file", "key": KEY});
    assert!(!account_stays_forwarded(&fx.ctx, "account.adopt", &params));
    let reply = account_adopt(&fx.ctx, params).await.unwrap();
    assert_eq!(reply["account"]["connection"]["models"][0]["id"], "mx");
    assert_eq!(
        std::fs::read_to_string(fx.ctx.pacer_home.join("secrets/ext.key")).unwrap(),
        KEY
    );
    assert!(!reply.to_string().contains(KEY));
}

fn walk(root: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path)
            } else {
                out.push(path)
            }
        }
    }
    out
}

#[tokio::test]
async fn opencode_discovery_refuses_a_concurrent_orphan_edit() {
    let fx = Fx::new();
    let path = fx.ctx.pacer_home.join("strategy.yaml");
    let orphan = BASE.replace("accounts:\n", "accounts:\n  fixture: {kind: endpoint, source: opencode, provider: fixture, usage: metered}\n");
    std::fs::write(&path, &orphan).unwrap();
    let started = fx.ctx.home.join("discovery-started");
    let resume = fx.ctx.home.join("discovery-resume");
    fx.script("opencode", &format!(
        "touch '{}'\nwhile [ ! -f '{}' ]; do sleep 0.02; done\nprintf '[{{\"id\":\"fixture\",\"name\":\"Fixture\"}}]'",
        started.display(), resume.display()));
    let add = fx.add(
        json!({"kind":"endpoint", "source":"opencode", "provider":"fixture",
        "model":"coder", "name":"fixture", "test":false}),
    );
    let edit = async {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !started.exists() {
            assert!(
                std::time::Instant::now() < deadline,
                "discovery did not start"
            );
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        let concurrent = orphan.replace("usage: metered", "usage: unmetered");
        std::fs::write(&path, &concurrent).unwrap();
        std::fs::write(&resume, "").unwrap();
        concurrent
    };
    let (reply, concurrent) = tokio::join!(add, edit);
    assert_eq!(reply.unwrap_err().code, Code::Conflict);
    assert_eq!(fx.strategy(), concurrent);
    assert!(!fx.ctx.pacer_home.join("endpoints/state.json").exists());
}

#[tokio::test]
async fn paid_boundary_refuses_roleless_executor_cwd() {
    if let Ok(root) = std::env::var("PACER_PAID_BOUNDARY_FIXTURE") {
        let home = PathBuf::from(root);
        let ctx = Ctx::with(
            home.join("home"),
            home.join("pacer"),
            HashMap::new(),
            1000.0,
        );
        let path = ctx.pacer_home.join("strategy.yaml");
        let before = std::fs::read(&path).unwrap();
        let result =
            pacer_account_ops::account_set(&ctx, json!({"name":"claude","allow_paid":true})).await;
        assert_eq!(result.unwrap_err().code, Code::NotAllowed);
        assert_eq!(std::fs::read(path).unwrap(), before);
        return;
    }
    let fx = Fx::new();
    let cwd = fx
        .ctx
        .pacer_home
        .join("worktrees/repo/t-20261214-120000-abcd");
    std::fs::create_dir_all(&cwd).unwrap();
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "paid_boundary_refuses_roleless_executor_cwd",
            "--nocapture",
        ])
        .env_clear()
        .env("PACER_PAID_BOUNDARY_FIXTURE", fx.dir.path())
        .env("HOME", &fx.ctx.home)
        .env("PACER_HOME", &fx.ctx.pacer_home)
        .env("PACER_LOGIN_ENV", "off")
        .current_dir(cwd)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
}
