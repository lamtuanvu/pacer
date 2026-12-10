#![allow(clippy::unwrap_used)]
use super::*;
use std::fs;

fn home(now: f64) -> (tempfile::TempDir, Ctx) {
    let dir = tempfile::tempdir().unwrap();
    let ctx = Ctx::with(
        dir.path().into(),
        dir.path().into(),
        Default::default(),
        now,
    );
    (dir, ctx)
}

fn model(id: &str, context: Value, release: Value, cost: Value) -> Value {
    json!({"id":id,"name":id.to_uppercase(),"toolCall":true,"input":["text"],"output":["text"],"context":context,"outputLimit":null,"costIn":cost,"costOut":null,"release":release})
}

fn cache(ctx: &Ctx, fetched: f64, models: Value) {
    fs::create_dir_all(ctx.pacer_home.join("cache")).unwrap();
    fs::write(
        ctx.pacer_home.join("cache/models.json"),
        json!({"fetchedAt":fetched,"providers":{"acme":{"id":"acme","name":"Acme","env":[],"api":null,"models":models}}}).to_string(),
    )
    .unwrap();
}

#[tokio::test]
async fn connect_names_the_sign_in_command_after_zod_checks() {
    let (_dir, ctx) = home(1.0);
    assert_eq!(
        executor_setup_connect(&ctx, json!({"provider": "acme"}))
            .await
            .unwrap(),
        json!({"connected": false, "command": "opencode auth login --standalone acme"})
    );
    assert_eq!(
        executor_setup_connect(&ctx, json!({"provider": "-x", "key": ""}))
            .await
            .err()
            .unwrap()
            .message,
        "provider: Invalid string: must match pattern /^[a-z0-9][a-z0-9._-]*$/; key: Too small: expected string to have >=1 characters"
    );
}

#[tokio::test]
async fn models_rank_fresh_catalog_entries() {
    let (_dir, ctx) = home(1000.0);
    let params = json!({"provider": "acme", "group": "catalog"});
    cache(
        &ctx,
        900.0,
        json!([
            model("big", json!(200_000), json!("2025-01-01"), json!(1)),
            model("small", json!(null), json!(null), json!(null)),
            model("my-coder", json!(8_000), json!(null), json!(2)),
        ]),
    );
    let out = executor_setup_models(&ctx, params.clone()).await.unwrap();
    assert_eq!(out["pick"]["id"], "my-coder");
    let rest: Vec<_> = out["rest"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["id"].clone())
        .collect();
    assert_eq!(rest, [json!("big"), json!("small")]);
    assert_eq!(out["rest"][1]["context"], 128_000);
    assert_eq!(out["usage"], json!({"usage":"metered","known":true}));
    assert_eq!(
        models_params(&json!({"provider": ""}))
            .err()
            .unwrap()
            .message,
        "provider: Too small: expected string to have >=1 characters; group: Invalid option: expected one of \"signed_in\"|\"local\"|\"catalog\""
    );
}

fn stub_opencode(dir: &std::path::Path, ctx: &mut Ctx, listing: &str) {
    use std::os::unix::fs::PermissionsExt;
    let bin = dir.join("bin");
    fs::create_dir_all(&bin).unwrap();
    fs::write(
        bin.join("opencode"),
        format!("#!/bin/sh\nprintf '%s\\n' {listing}\n"),
    )
    .unwrap();
    fs::set_permissions(bin.join("opencode"), fs::Permissions::from_mode(0o755)).unwrap();
    ctx.env
        .insert("PATH".into(), format!("{}:/usr/bin:/bin", bin.display()));
}

#[tokio::test]
async fn models_are_narrowed_to_what_opencode_serves() {
    let (dir, mut ctx) = home(1000.0);
    cache(
        &ctx,
        900.0,
        json!([
            model("big", json!(200_000), json!(null), json!(1)),
            model("gone", json!(300_000), json!(null), json!(1)),
        ]),
    );
    stub_opencode(dir.path(), &mut ctx, "'acme/big' 'other/x'");
    let out = executor_setup_models(&ctx, json!({"provider": "acme", "group": "signed_in"}))
        .await
        .unwrap();
    assert_eq!(out["pick"]["id"], "big");
    assert_eq!(out["rest"], json!([]));
    assert_eq!(out["filtered"], "catalog");
}

#[tokio::test]
async fn a_stale_catalog_is_used_when_its_host_is_down() {
    let (_dir, mut ctx) = home(1000.0 + 24.0 * 3600.0);
    cache(
        &ctx,
        900.0,
        json!([model("a", json!(1), json!(null), json!(null))]),
    );
    ctx.env.insert(
        "PACER_TEST_CATALOG_URL".into(),
        "http://127.0.0.1:1/api.json".into(),
    );
    let out = executor_setup_models(&ctx, json!({"provider": "acme", "group": "catalog"}))
        .await
        .unwrap();
    assert_eq!(out["pick"]["id"], "a");
}

#[tokio::test]
async fn without_a_catalog_entry_the_ids_come_from_opencode_or_a_local_server() {
    let (dir, mut ctx) = home(1000.0);
    ctx.env.insert(
        "PACER_TEST_CATALOG_URL".into(),
        "http://127.0.0.1:1/api.json".into(),
    );
    // OpenCode cannot list: a note, never "no models".
    let out = executor_setup_models(&ctx, json!({"provider": "nova", "group": "signed_in"}))
        .await
        .unwrap();
    assert_eq!(out["pick"], Value::Null);
    assert_eq!(out["filtered"], "ids");
    assert_eq!(
        out["note"],
        "OpenCode could not list models for nova; enter a model id."
    );
    stub_opencode(
        dir.path(),
        &mut ctx,
        "'nova/chat-1' 'nova/text-embedding-3' 'nova/chat-coder'",
    );
    let out = executor_setup_models(&ctx, json!({"provider": "nova", "group": "signed_in"}))
        .await
        .unwrap();
    assert_eq!(out["pick"]["id"], "chat-coder");
    assert_eq!(out["rest"][0]["id"], "chat-1");
    assert_eq!(
        out["rest"].as_array().unwrap().len(),
        1,
        "embedding ids are not chat models"
    );
    // A local server that is not there lists nothing.
    let out = executor_setup_models(
        &ctx,
        json!({"provider": "ollama", "group": "local", "base_url": "http://127.0.0.1:1/v1"}),
    )
    .await
    .unwrap();
    assert_eq!(out["pick"], Value::Null);
    assert_eq!(out["usage"], json!({"usage":"unmetered","known":true}));
}
