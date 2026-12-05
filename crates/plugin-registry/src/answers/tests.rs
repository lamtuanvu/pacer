#![allow(clippy::unwrap_used)]

use super::{ResultStaging, secrets_resolve};
use crate::{PluginRegistry, RegistryEnv};
use pacer_foundation::Ctx;
use pacer_store::{TaskStore, assistant};
use serde_json::json;
use std::{collections::HashMap, fs, process::Command};
use tempfile::TempDir;

fn ctx_with_home() -> (Ctx, TempDir) {
    let dir = TempDir::new().unwrap();
    let home = dir.path().to_path_buf();
    let pacer_home = home.clone();
    let ctx = Ctx::with(home.clone(), pacer_home, HashMap::new(), 1.0);
    (ctx, dir)
}

fn seed_assistant(ctx: &Ctx, account: &str) {
    let mut store = TaskStore::open(&ctx.pacer_home).unwrap();
    let db = assistant::database(&mut store).unwrap();
    let current = assistant::read_settings(db).unwrap().unwrap();
    assert!(matches!(
        assistant::write_settings(
            db,
            current.runner,
            Some(account.into()),
            None,
            None,
            None,
            current.rev
        ),
        Ok(assistant::SettingsWrite::Saved(_))
    ));
}

fn empty_registry(ctx: &Ctx) -> PluginRegistry {
    PluginRegistry::new(vec![], RegistryEnv::from_ctx(ctx))
}

fn security_stub(root: &std::path::Path, bun: &str) -> String {
    let bin = root.join("bin");
    fs::create_dir_all(&bin).unwrap();
    let store = root.join("kc");
    fs::create_dir_all(&store).unwrap();
    let script = format!(
        r#"#!/usr/bin/env {bun}
const {{existsSync,readFileSync,writeFileSync}}=require('fs');const path=require('path');
const store={store};
const flag=(a,f)=>{{const i=a.indexOf(f);return i<0?'':a[i+1]??''}};
const file=(s,a)=>path.join(store,s+'.'+a.replaceAll('/','_'));
const run=(args)=>{{
  if(args[0]==='find-generic-password'&&!existsSync(file(flag(args,'-s'),flag(args,'-a'))))return 44;
  if(args.includes('-w')){{process.stdout.write(readFileSync(file(flag(args,'-s'),flag(args,'-a')),'utf8'));}}
  return 0;
}};
process.exit(run(process.argv.slice(2)));
"#,
        bun = bun,
        store = serde_json::to_string(&store.to_string_lossy()).unwrap()
    );
    let path = bin.join("security");
    fs::write(&path, script).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    }
    format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    )
}

#[test]
fn assistant_key_from_file() {
    let (ctx, _dir) = ctx_with_home();
    seed_assistant(&ctx, "e1");
    fs::create_dir_all(ctx.pacer_home.join("secrets")).unwrap();
    fs::write(ctx.pacer_home.join("secrets/e1.key"), "k").unwrap();
    fs::write(
        ctx.pacer_home.join("strategy.yaml"),
        "planner: claude-code\naccounts:\n  claude-code: {kind: claude}\n  e1: {kind: endpoint, usage: unmetered, connection: {api: openai-compatible, base_url: \"http://127.0.0.1:9/v1\", key: file, models: [{id: m, context: 100, output: 10, tools: false}]}}\nrunners:\n  opencode#e1: {model: m}\n",
    )
    .unwrap();
    let reg = empty_registry(&ctx);
    assert_eq!(
        secrets_resolve(&ctx, &reg, "pacer-assistant", "endpoint:e1").unwrap(),
        Some("k".into())
    );
    assert_eq!(
        secrets_resolve(&ctx, &reg, "pacer-assistant", "endpoint/e1").unwrap(),
        Some("k".into())
    );
}

#[test]
fn other_plugin_is_refused() {
    let (ctx, _dir) = ctx_with_home();
    seed_assistant(&ctx, "e1");
    fs::write(
        ctx.pacer_home.join("strategy.yaml"),
        "planner: claude-code\naccounts:\n  claude-code: {kind: claude}\n  e1: {kind: endpoint, usage: unmetered, connection: {api: openai-compatible, base_url: \"http://127.0.0.1:9/v1\", key: file, models: [{id: m, context: 100, output: 10, tools: false}]}}\nrunners:\n  opencode#e1: {model: m}\n",
    )
    .unwrap();
    fs::create_dir_all(ctx.pacer_home.join("secrets")).unwrap();
    fs::write(ctx.pacer_home.join("secrets/e1.key"), "k").unwrap();
    let reg = empty_registry(&ctx);
    let err = secrets_resolve(&ctx, &reg, "pacer-notify", "endpoint:e1").unwrap_err();
    assert_eq!(err.code, pacer_foundation::api::Code::CapabilityDenied);
    assert!(err.message.contains("pacer-notify"));
}

#[test]
fn other_account_is_refused() {
    let (ctx, _dir) = ctx_with_home();
    seed_assistant(&ctx, "e1");
    let reg = empty_registry(&ctx);
    let err = secrets_resolve(&ctx, &reg, "pacer-assistant", "endpoint:e2").unwrap_err();
    assert_eq!(err.code, pacer_foundation::api::Code::CapabilityDenied);
    assert_eq!(
        err.message,
        "That secret is not the assistant's account key."
    );
}

#[test]
fn env_key() {
    let (mut ctx, _dir) = ctx_with_home();
    seed_assistant(&ctx, "e1");
    ctx.env.insert("K".into(), "v".into());
    fs::write(
        ctx.pacer_home.join("strategy.yaml"),
        "planner: claude-code\naccounts:\n  claude-code: {kind: claude}\n  e1: {kind: endpoint, usage: unmetered, connection: {api: openai-compatible, base_url: \"http://127.0.0.1:9/v1\", key: env:K, models: [{id: m, context: 100, output: 10, tools: false}]}}\nrunners:\n  opencode#e1: {model: m}\n",
    )
    .unwrap();
    let reg = empty_registry(&ctx);
    assert_eq!(
        secrets_resolve(&ctx, &reg, "pacer-assistant", "endpoint:e1").unwrap(),
        Some("v".into())
    );
}

#[test]
fn keychain_miss_is_null() {
    let (mut ctx, dir) = ctx_with_home();
    seed_assistant(&ctx, "e1");
    let bun = if Command::new("bun").arg("--version").output().is_ok() {
        "bun"
    } else {
        "/usr/bin/env"
    };
    ctx.env
        .insert("PATH".into(), security_stub(dir.path(), bun));
    fs::write(
        ctx.pacer_home.join("strategy.yaml"),
        "planner: claude-code\naccounts:\n  claude-code: {kind: claude}\n  e1: {kind: endpoint, usage: unmetered, connection: {api: openai-compatible, base_url: \"http://127.0.0.1:9/v1\", key: keychain, models: [{id: m, context: 100, output: 10, tools: false}]}}\nrunners:\n  opencode#e1: {model: m}\n",
    )
    .unwrap();
    let reg = empty_registry(&ctx);
    assert_eq!(
        secrets_resolve(&ctx, &reg, "pacer-assistant", "endpoint:e1").unwrap(),
        None
    );
}

#[test]
fn chunks_assemble_within_bounds() {
    use base64::Engine;
    let body = b"[1,2]";
    let mut staging = ResultStaging::new().unwrap();
    staging
        .stage(
            0,
            &base64::engine::general_purpose::STANDARD.encode(&body[..2]),
        )
        .unwrap();
    staging
        .stage(
            2,
            &base64::engine::general_purpose::STANDARD.encode(&body[2..]),
        )
        .unwrap();
    assert_eq!(staging.finish(body.len()).unwrap(), json!([1, 2]));
    let mut gap = ResultStaging::new().unwrap();
    gap.stage(0, &base64::engine::general_purpose::STANDARD.encode(b"x"))
        .unwrap();
    assert!(gap.stage(2, "eHh4").is_err());
    let mut big = ResultStaging::new().unwrap();
    let chunk = base64::engine::general_purpose::STANDARD.encode(vec![b'a'; 262_145]);
    assert!(big.stage(0, &chunk).is_err());
}
