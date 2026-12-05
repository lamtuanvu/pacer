#![allow(clippy::unwrap_used, clippy::expect_used)]

use super::*;
use crate::BundledRow;
use pacer_foundation::Ctx;
use pacer_store::read_activity;
use serde_json::json;
use std::{fs, path::PathBuf, sync::Mutex};

static HOME_ID: Mutex<usize> = Mutex::new(0);

fn state(reg: &PluginRegistry, ctx: &Ctx, id: &str) -> (String, Option<String>) {
    let e = reg
        .snapshot(ctx)
        .unwrap()
        .into_iter()
        .find(|e| e["id"] == id)
        .unwrap();
    (
        e["state"].as_str().unwrap().into(),
        e["error"].as_str().map(str::to_owned),
    )
}

fn bundled_rows(ids: &[&str]) -> Vec<BundledRow> {
    pacer_bundled::ordered()
        .into_iter()
        .filter(|(id, _, _)| ids.contains(id))
        .map(|(id, manifest, exe)| BundledRow::from_ordered(id, manifest, exe))
        .collect()
}

struct Home {
    root: PathBuf,
    pacer_home: PathBuf,
}

impl Home {
    fn new() -> Self {
        let n = {
            let mut g = HOME_ID.lock().unwrap();
            *g += 1;
            *g
        };
        let root = std::env::temp_dir().join(format!("pacer-registry-test-{n}"));
        let pacer_home = root.join(".pacer");
        fs::create_dir_all(pacer_home.join("plugins")).unwrap();
        let link = pacer_home.join("link");
        fs::create_dir_all(&link).unwrap();
        fs::write(link.join("latest.json"), r#"{"v":1,"seq":0,"at":0}"#).unwrap();
        fs::write(link.join("outbox.jsonl"), "").unwrap();
        fs::write(
            pacer_home.join("strategy.yaml"),
            "planner: claude-code\nproviders:\n  claude-code: {}\n",
        )
        .unwrap();
        Self { root, pacer_home }
    }

    fn installed(&self, folder: &str, manifest: serde_json::Value) {
        let dir = self.pacer_home.join("plugins").join(folder);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("pacer-plugin.json"), manifest.to_string()).unwrap();
    }

    fn strategy_plugins(&self, patch: serde_json::Value) {
        let mut yaml = fs::read_to_string(self.pacer_home.join("strategy.yaml")).unwrap();
        if let Some(disabled) = patch.get("disabled") {
            yaml.push_str(&format!(
                "plugins:\n  disabled:\n{}\n",
                disabled
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|v| format!("    - {}", v.as_str().unwrap()))
                    .collect::<Vec<_>>()
                    .join("\n")
            ));
        }
        if let Some(installed) = patch.get("installed") {
            yaml.push_str("plugins:\n  installed:\n");
            for (id, grant) in installed.as_object().unwrap() {
                yaml.push_str(&format!("    {id}:\n"));
                yaml.push_str(&format!("      version: \"{}\"\n", grant["version"]));
                if let Some(caps) = grant.get("capabilities") {
                    yaml.push_str("      capabilities:\n");
                    for cap in caps.as_array().unwrap() {
                        yaml.push_str(&format!("        - {}\n", cap.as_str().unwrap()));
                    }
                }
                if let Some(surfaces) = grant.get("surfaces") {
                    yaml.push_str("      surfaces:\n");
                    for s in surfaces.as_array().unwrap() {
                        yaml.push_str(&format!("        - {}\n", s.as_str().unwrap()));
                    }
                }
            }
        }
        fs::write(self.pacer_home.join("strategy.yaml"), yaml).unwrap();
    }

    fn ctx(&self) -> Ctx {
        Ctx::with(
            self.root.clone(),
            self.pacer_home.clone(),
            std::collections::HashMap::new(),
            1.0,
        )
    }

    fn activity(&self) -> String {
        let ctx = self.ctx();
        read_activity(&ctx, &Default::default())
            .unwrap()
            .entries
            .into_iter()
            .map(|e| e["text"].as_str().unwrap_or("").to_owned())
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn plugin_publishes(&self, id: &str) -> usize {
        let ctx = self.ctx();
        pacer_store::read_outbox_since(&ctx, 0.0)
            .unwrap_or_default()
            .into_iter()
            .filter(|event| {
                event["envelope"]["data"]["kind"] == "plugin"
                    && event["envelope"]["data"]["id"] == id
            })
            .count()
    }
}

#[test]
fn installed_without_grant_needs_one_naming_capabilities_and_surfaces() {
    let home = Home::new();
    home.installed(
        "acme-x",
        json!({"id":"acme-x","version":"1.0.0","publisher":"acme","host":">=1.2.0","entry":"main.js",
            "contributes":{"ui":{"status":[{"id":"s","title":"S","view":"text"}]}},"capabilities":[{"name":"net.http","scopes":["example.com"]}]}),
    );
    let reg = PluginRegistry::new(vec![], RegistryEnv::for_tests(&home.root));
    assert_eq!(
        state(&reg, &home.ctx(), "acme-x"),
        (
            "needs_grant".into(),
            Some("needs a grant for net.http, status surfaces".into())
        )
    );
}

#[test]
fn installed_refusals_use_the_ts_texts() {
    let home = Home::new();
    home.installed("acme-y", json!({"id":"other","version":"1.0.0","publisher":"acme","host":">=1.0.0","entry":"main.js","contributes":{},"capabilities":[]}));
    home.installed("acme-z", json!({"id":"acme-z","version":"1.0.0","publisher":"acme","host":">=1.0.0","entry":"../x.js","contributes":{},"capabilities":[]}));
    home.installed("acme-a", json!({"id":"acme-a","version":"1.0.0","publisher":"acme","host":">=1.0.0","entry":"m.js","contributes":{"assistant":{}},"capabilities":[]}));
    let reg = PluginRegistry::new(vec![], RegistryEnv::for_tests(&home.root));
    let ctx = home.ctx();
    assert_eq!(
        state(&reg, &ctx, "acme-y").1.unwrap(),
        "manifest id other does not match folder acme-y"
    );
    assert_eq!(
        state(&reg, &ctx, "acme-z").1.unwrap(),
        "entry must be a relative path inside the plugin folder"
    );
    assert_eq!(
        state(&reg, &ctx, "acme-a").1.unwrap(),
        "only bundled plugins may serve the assistant extension point until installed plugins are sandboxed"
    );
}

#[test]
fn three_crashes_within_a_minute_hold_the_plugin_failing() {
    let home = Home::new();
    let reg = PluginRegistry::new(
        bundled_rows(&["pacer-notify"]),
        RegistryEnv::for_tests(&home.root),
    );
    let ctx = home.ctx();
    reg.record_crash_at(&ctx, "pacer-notify", "exited with code 1", 1_000)
        .unwrap();
    let e = reg
        .snapshot(&ctx)
        .unwrap()
        .into_iter()
        .find(|e| e["id"] == "pacer-notify")
        .unwrap();
    assert_eq!(
        (
            e["state"].clone(),
            e["error"].clone(),
            e["restarts"].clone()
        ),
        (json!("idle"), json!("exited with code 1"), json!(1))
    );
    assert_eq!(reg.next_start_at("pacer-notify"), Some(2_000));
    reg.record_crash_at(&ctx, "pacer-notify", "exited with code 1", 2_000)
        .unwrap();
    assert_eq!(reg.next_start_at("pacer-notify"), Some(4_000));
    reg.record_crash_at(&ctx, "pacer-notify", "exited with code 1", 3_000)
        .unwrap();
    assert_eq!(
        state(&reg, &ctx, "pacer-notify"),
        (
            "failing".into(),
            Some("exited with code 1; 3 failures within a minute".into())
        )
    );
    assert!(home.activity().contains(
        "Plugin pacer-notify is failing · exited with code 1; 3 failures within a minute"
    ));
    reg.reset(&ctx, "pacer-notify").unwrap();
    assert_eq!(state(&reg, &ctx, "pacer-notify").0, "idle");
}

#[test]
fn crashes_older_than_the_window_do_not_count() {
    let home = Home::new();
    let reg = PluginRegistry::new(
        bundled_rows(&["pacer-notify"]),
        RegistryEnv::for_tests(&home.root),
    );
    let ctx = home.ctx();
    for at in [1_000, 2_000, 62_500] {
        reg.record_crash_at(&ctx, "pacer-notify", "exited on SIGKILL", at)
            .unwrap();
    }
    assert_eq!(state(&reg, &ctx, "pacer-notify").0, "idle");
}

#[test]
fn missing_sibling_starts_refused_without_an_event() {
    let home = Home::new();
    let reg = PluginRegistry::with_options(
        bundled_rows(&["assistant-pacer"]),
        RegistryEnv::for_tests(&home.root),
        RegistryOptions {
            read_only: true,
            ..RegistryOptions::default()
        },
    );
    let before = home.plugin_publishes("assistant-pacer");
    assert_eq!(
        state(&reg, &home.ctx(), "assistant-pacer"),
        (
            "refused".into(),
            Some(
                "native executable pacer-assistant-pacer is not installed next to pacer-core"
                    .into()
            )
        )
    );
    assert_eq!(home.plugin_publishes("assistant-pacer"), before);
}

#[test]
fn disabling_bumps_the_ui_epoch_and_publishes_once() {
    let home = Home::new();
    let reg = PluginRegistry::new(
        bundled_rows(&["pacer-notify"]),
        RegistryEnv::for_tests(&home.root),
    );
    let ctx = home.ctx();
    let outbox_before = home.plugin_publishes("pacer-notify");
    let before = reg.snapshot(&ctx).unwrap()[0]["epoch"]
        .as_str()
        .unwrap()
        .to_owned();
    home.strategy_plugins(json!({"disabled":["pacer-notify"]}));
    let after = reg.snapshot(&ctx).unwrap()[0]["epoch"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(before.split(':').next(), after.split(':').next());
    assert_eq!(after.rsplit(':').next(), Some("1"));
    assert_eq!(home.plugin_publishes("pacer-notify"), outbox_before + 1);
}
