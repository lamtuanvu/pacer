#![allow(clippy::unwrap_used)]
#![allow(clippy::result_large_err)]
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError, OpFuture},
};
use pacer_plugin_ops::{
    mutations::{MUTATION_OPERATIONS, MutationOperations, MutationRuntime},
    public::{Entry, OPERATIONS, PublicRegistry},
    settings, ui,
};
use serde_json::{Value, json};
use std::fs;

struct Host {
    entries: Vec<Entry>,
    calls: Vec<String>,
    pending: bool,
    ttl: Value,
    /// What Core answers to `changed`: the notes about plugin skill files.
    changed: Value,
    /// Runs inside `ui.render`, as a change that arrives while a render is out.
    during_render: Option<Box<dyn Fn() + Send>>,
}
impl MutationRuntime for Host {
    fn refresh(&mut self, ctx: &Ctx) -> Result<Vec<Entry>, CoreError> {
        self.entries
            .retain(|e| e.bundled || ctx.pacer_home.join("plugins").join(&e.id).exists());
        for e in &mut self.entries {
            if e.state == "needs_grant" {
                continue;
            }
            if !e.bundled {
                let disabled = pacer_plugin_ops::public_config(ctx)
                    .ok()
                    .and_then(|c| c["disabled"].as_array().cloned())
                    .unwrap_or_default();
                if disabled.iter().any(|v| v == &e.id) {
                    e.state = "disabled".into();
                    e.pid = None;
                    continue;
                }
            }
            if e.state == "disabled" {
                e.state = "idle".into();
            }
        }
        Ok(self.entries.clone())
    }
    fn call<'a>(&'a mut self, _: &'a Ctx, id: &'a str, method: &'a str, _: Value) -> OpFuture<'a> {
        Box::pin(async move {
            if self.pending {
                std::future::pending::<()>().await;
            }
            self.calls.push(method.into());
            let e = self.entries.iter_mut().find(|e| e.id == id).unwrap();
            if !["idle", "starting", "ready"].contains(&e.state.as_str()) {
                return Err(CoreError::new(
                    Code::PluginUnavailable,
                    format!("plugin {id} is {}", e.state),
                ));
            }
            e.state = "ready".into();
            e.pid = Some(123);
            e.protocol = Some("1.10.0".into());
            e.served = vec!["diagnostic".into(), "ui".into()];
            Ok(match method {
                "ui.render" => {
                    if let Some(hook) = &self.during_render {
                        hook();
                    }
                    json!({"document":{"type":"text","text":"hi"},"ttlS":self.ttl.clone()})
                }
                "ui.action" => json!({"result":"refresh"}),
                "ui.settings.validate" => json!({"ok":true}),
                _ => json!({}),
            })
        })
    }
    fn stop<'a>(&'a mut self, _: &'a Ctx, id: &'a str) -> OpFuture<'a> {
        Box::pin(async move {
            if let Some(e) = self.entries.iter_mut().find(|e| e.id == id) {
                e.state = "disabled".into();
                e.pid = None;
            }
            Ok(json!(null))
        })
    }
    fn reset(&mut self, id: &str) {
        if let Some(e) = self.entries.iter_mut().find(|e| e.id == id) {
            e.state = "idle".into();
            e.pid = None;
        }
    }
    fn changed<'a>(&'a mut self, _: &'a Ctx, _: &'a str, _: bool) -> OpFuture<'a> {
        let answer = self.changed.clone();
        Box::pin(async move { Ok(answer) })
    }
    fn log(&mut self, _: &Ctx, _: &str, _: &str) {}
}

fn fixture() -> (tempfile::TempDir, Ctx, Host, MutationOperations) {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().canonicalize().unwrap();
    let ctx = Ctx::with(home.clone(), home, Default::default(), 0.0);
    fs::write(
        ctx.pacer_home.join("strategy.yaml"),
        "planner: claude-code\naccounts:\n  claude: {kind: claude}\nrunners:\n  claude-code: {}\n# keep me\n",
    )
    .unwrap();
    fs::create_dir_all(ctx.pacer_home.join("plugins/fx-ui")).unwrap();
    let manifest = json!({"id":"fx-ui","version":"1.0.0","publisher":"fixture","host":"*","capabilities":[{"name":"config.get"}],"contributes":{"ui":{"activity":[{"id":"checklist","title":"Checklist","icon":"list","view":"main"}],"panelTabs":[{"id":"checklist-tab","title":"Checklist","icon":"list","view":"main","context":"task"}],"status":[{"id":"open-items","title":"Items","view":"status"}],"settings":[{"id":"settings","title":"Settings","schema":{"fields":{"required":{"type":"boolean","title":"Required"},"items":{"type":"array","title":"Items","items":{"type":"string"},"maxItems":10}}}}]}}});
    let host = Host {
        entries: vec![Entry {
            id: "fx-ui".into(),
            manifest: Some(manifest),
            bundled: false,
            off_by_default: false,
            grant: Value::Null,
            state: "needs_grant".into(),
            error: None,
            pid: None,
            served: vec![],
            protocol: None,
            restarts: 0,
        }],
        calls: vec![],
        pending: false,
        ttl: json!(60),
        changed: json!(null),
        during_render: None,
    };
    (dir, ctx, host, MutationOperations::default())
}

#[tokio::test]
async fn registry_keeps_mutations_forwarded() {
    let (_dir, ctx, host, _) = fixture();
    let fallback = PublicRegistry::default();
    assert!(fallback.native_names().is_empty());
    let mut native = PublicRegistry::with_runtime(Box::new(ReadHost(host.entries.clone())));
    assert_eq!(native.native_names(), OPERATIONS);
    for op in MUTATION_OPERATIONS {
        assert!(native.dispatch(&ctx, op, json!({})).await.is_none(), "{op}");
    }
    assert!(
        native
            .dispatch(&ctx, "plugin.list", json!({}))
            .await
            .unwrap()
            .is_ok()
    );
}

struct ReadHost(Vec<Entry>);
impl pacer_plugin_ops::public::Runtime for ReadHost {
    fn refresh(&mut self, _: &Ctx) -> Result<Vec<Entry>, CoreError> {
        Ok(self.0.clone())
    }
    fn call<'a>(&'a mut self, _: &'a Ctx, _: &'a str, _: &'a str, _: Value) -> OpFuture<'a> {
        Box::pin(async { Ok(json!({})) })
    }
}

#[tokio::test]
async fn enable_settings_visibility_render_action_disable_remove() {
    let (_dir, ctx, mut host, ops) = fixture();
    assert_eq!(
        ops.call(&ctx, &mut host, "plugin.enable", json!({"id":"fx-ui"}))
            .await
            .unwrap(),
        json!({"id":"fx-ui","state":"needs_grant","needs":["config.get"],"surfaces":["activity","panelTabs","settings","status"]})
    );
    assert_eq!(
        ops.call(
            &ctx,
            &mut host,
            "plugin.enable",
            json!({"id":"fx-ui","grant":true})
        )
        .await
        .unwrap()["state"],
        "idle"
    );
    let rows: Value = serde_json::from_str(include_str!(
        "../../../test/fixtures/plugin-strategy-byte-parity.json"
    ))
    .unwrap();
    let golden = rows
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["name"] == "public-enable-grant-order")
        .unwrap();
    assert_eq!(
        fs::read_to_string(ctx.pacer_home.join("strategy.yaml")).unwrap(),
        golden["after"].as_str().unwrap()
    );
    let p = json!({"plugin":"fx-ui","values":{"required":true,"items":["a","b"]},"expect_rev":0.0});
    assert_eq!(
        ops.call(&ctx, &mut host, "plugin.settings.set", p.clone())
            .await
            .unwrap()["rev"]
            .as_f64(),
        Some(1.0)
    );
    let err = ops
        .call(&ctx, &mut host, "plugin.settings.set", p)
        .await
        .unwrap_err();
    assert_eq!(err.code, Code::Conflict);
    let vis = json!({"plugin":"fx-ui","surface":"activity","id":"checklist","visible":false,"expect_rev":1});
    assert_eq!(
        ops.call(&ctx, &mut host, "plugin.ui.visibility", vis)
            .await
            .unwrap()["rev"]
            .as_f64(),
        Some(2.0)
    );
    let context = json!({"route":"overview","theme":"light"});
    let render = ops
        .call(
            &ctx,
            &mut host,
            "plugin.ui.render",
            json!({"plugin":"fx-ui","surface":"activity","id":"checklist","context":context}),
        )
        .await
        .unwrap();
    assert_eq!(render["document"]["type"], "text");
    assert!(host.calls.contains(&"ui.render".into()));
    let action = ops
        .call(
            &ctx,
            &mut host,
            "plugin.ui.action",
            json!({"plugin":"fx-ui","surface":"activity","id":"checklist","action":"run","context":context,"requestId":"r1"}),
        )
        .await
        .unwrap();
    assert_eq!(action["result"], "refresh");
    assert_eq!(
        ops.call(&ctx, &mut host, "plugin.disable", json!({"id":"fx-ui"}))
            .await
            .unwrap()["state"],
        "disabled"
    );
    assert_eq!(
        ops.call(&ctx, &mut host, "plugin.remove", json!({"id":"fx-ui"}))
            .await
            .unwrap(),
        json!({"id":"fx-ui","removed":true})
    );
    assert!(!ctx.pacer_home.join("plugins/fx-ui").exists());
    assert_eq!(
        ops.call(&ctx, &mut host, "plugin.install", json!({}))
            .await
            .unwrap_err()
            .code,
        Code::NotAllowed
    );
}

/// The planner opt-in belongs to the plugin the person allowed, not to whatever takes its id later.
#[tokio::test]
async fn a_first_grant_and_a_removal_forget_the_planner_opt_in() {
    let (_dir, ctx, mut host, ops) = fixture();
    let file = ctx.pacer_home.join("plugin-tools.json");
    let allow = || fs::write(&file, "{\"v\":1,\"planner\":[\"fx-ui\",\"other\"]}\n").unwrap();
    let left = "{\"v\":1,\"planner\":[\"other\"]}\n";
    let grant = json!({"id":"fx-ui","grant":true});
    allow();
    ops.call(&ctx, &mut host, "plugin.enable", grant.clone())
        .await
        .unwrap();
    assert_eq!(fs::read_to_string(&file).unwrap(), left);
    allow();
    ops.call(&ctx, &mut host, "plugin.enable", grant)
        .await
        .unwrap();
    assert!(fs::read_to_string(&file).unwrap().contains("fx-ui"));
    ops.call(&ctx, &mut host, "plugin.remove", json!({"id":"fx-ui"}))
        .await
        .unwrap();
    assert_eq!(fs::read_to_string(&file).unwrap(), left);
    assert_eq!(
        std::os::unix::fs::PermissionsExt::mode(&fs::metadata(&file).unwrap().permissions())
            & 0o777,
        0o600
    );
}

#[test]
fn typescript_parity_matrix() {
    let cases: Value = serde_json::from_str(include_str!(
        "../../../test/fixtures/plugin-public-parity.json"
    ))
    .unwrap();
    for c in cases["settings"].as_array().unwrap() {
        assert_eq!(
            settings::validate(&c["schema"], &c["values"]),
            c["errors"].as_array().unwrap().clone(),
            "{}",
            c["values"]
        );
    }
    let mut mismatches = vec![];
    for c in cases["documents"].as_array().unwrap() {
        let result = ui::parse(c["raw"].clone(), c["status"] == true);
        assert_eq!(result.is_ok(), c["result"]["ok"] == true, "{c}");
        match result {
            Ok(doc) => assert_eq!(doc, c["result"]["document"]),
            Err(error) => {
                if error != c["result"]["error"] {
                    mismatches.push(format!(
                        "{} => {error} != {}",
                        c["raw"], c["result"]["error"]
                    ));
                }
            }
        }
    }
    assert!(mismatches.is_empty(), "{}", mismatches.join("\n"));
}

#[test]
fn javascript_trim_and_utf16() {
    assert_eq!(settings::js_length("😀"), 2);
    assert_eq!(settings::js_trim("\u{feff} hi \u{a0}"), "hi");
    assert_eq!(settings::js_trim("\u{85}hi\u{85}"), "\u{85}hi\u{85}");
}

#[test]
fn settings_corruption_and_ecmascript_revision_rendering() {
    let (_dir, ctx, _, _) = fixture();
    fs::write(ctx.pacer_home.join("plugin-settings.json"), "{broken").unwrap();
    assert_eq!(settings::read(&ctx, "fx-ui").unwrap()["rev"], 0);
    assert!(fs::read_dir(&ctx.pacer_home).unwrap().any(|e| {
        e.unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with("plugin-settings.json.corrupt-")
    }));
    let record = json!({"fx-ui":{"rev":1e21,"values":{},"hidden":[]}});
    fs::write(
        ctx.pacer_home.join("plugin-settings.json"),
        record.to_string(),
    )
    .unwrap();
    let error = settings::save(&ctx, "fx-ui", json!({}), 0.0).unwrap_err();
    assert_eq!(
        error.message,
        "plugin fx-ui settings are at revision 1e+21, not 0"
    );
    assert_eq!(settings::js_number(-0.0), "0");
}

#[test]
fn settings_veto_is_validated_and_normalized() {
    assert!(ui::validate_result(json!({"ok":false})).is_err());
    assert!(
        ui::validate_result(json!({"ok":false,"errors":[{"path":3,"message":"invalid"}]})).is_err()
    );
    assert_eq!(
        ui::validate_result(json!({"ok":false,"errors":[{"path":"items","message":"e\u{301}\u{202e}","extra":"ignored"}]})).unwrap(),
        vec![json!({"path":"items","message":"é"})]
    );
}

#[tokio::test]
async fn cancelled_action_releases_its_inflight_slot() {
    let (_dir, ctx, mut host, ops) = fixture();
    ops.call(
        &ctx,
        &mut host,
        "plugin.enable",
        json!({"id":"fx-ui","grant":true}),
    )
    .await
    .unwrap();
    let p = json!({"plugin":"fx-ui","surface":"activity","id":"checklist","action":"run","context":{"route":"overview","theme":"light"},"requestId":"cancelled"});
    host.pending = true;
    assert!(
        tokio::time::timeout(
            std::time::Duration::from_millis(10),
            ops.call(&ctx, &mut host, "plugin.ui.action", p.clone())
        )
        .await
        .is_err()
    );
    host.pending = false;
    assert_eq!(
        ops.call(&ctx, &mut host, "plugin.ui.action", p)
            .await
            .unwrap()["result"],
        "refresh"
    );
}

#[tokio::test]
async fn shared_operation_number_matrix() {
    let cases: Value = serde_json::from_str(include_str!(
        "../../../test/fixtures/plugin-operation-number-parity.json"
    ))
    .unwrap();
    for row in cases.as_array().unwrap() {
        let value: Value =
            pacer_plugin_ops::json::parse(row["wire"].as_str().unwrap().as_bytes()).unwrap();
        let accepted = row["accepted"].as_bool().unwrap();
        let field = row["field"].as_str().unwrap();
        if field == "storedRev" {
            let (_dir, ctx, _, _) = fixture();
            fs::write(
                ctx.pacer_home.join("plugin-settings.json"),
                format!(
                    r#"{{"fx-ui":{{"rev":{},"values":{{"required":true}},"hidden":[]}}}}"#,
                    row["wire"].as_str().unwrap()
                ),
            )
            .unwrap();
            let record = settings::read(&ctx, "fx-ui").unwrap();
            assert_eq!(
                settings::js_json(&record["rev"]),
                row["normalized"].as_str().unwrap(),
                "{row}"
            );
            assert_eq!(
                record["values"],
                if accepted {
                    json!({"required":true})
                } else {
                    json!({})
                }
            );
        } else if field == "settingsInteger" {
            let schema = json!({"fields":{"Budget":{"type":"integer","title":"Budget","minimum":row["minimum"],"maximum":row["maximum"]}}});
            let errors = settings::validate(&schema, &json!({"Budget":value}));
            assert_eq!(
                errors,
                if accepted {
                    vec![]
                } else {
                    vec![json!({"path":"Budget","message":row["error"]})]
                },
                "{row}"
            );
        } else if field == "actionScalar" {
            let (_dir, ctx, mut host, ops) = fixture();
            ops.call(
                &ctx,
                &mut host,
                "plugin.enable",
                json!({"id":"fx-ui","grant":true}),
            )
            .await
            .unwrap();
            if accepted {
                assert_eq!(
                    settings::js_json(&value),
                    row["normalized"].as_str().unwrap(),
                    "{row}"
                );
            }
            let result = ops.call(&ctx, &mut host, "plugin.ui.action", json!({"plugin":"fx-ui","surface":"activity","id":"checklist","context":{"route":"overview","theme":"light"},"action":"run","requestId":"matrix","values":{"Budget":value}})).await;
            assert_eq!(result.is_ok(), accepted, "{row}");
            assert_eq!(
                host.calls.contains(&"ui.action".to_owned()),
                accepted,
                "{row}"
            );
        } else if field == "expect_rev" {
            for op in ["plugin.settings.set", "plugin.ui.visibility"] {
                let (_dir, ctx, mut host, ops) = fixture();
                ops.call(
                    &ctx,
                    &mut host,
                    "plugin.enable",
                    json!({"id":"fx-ui","grant":true}),
                )
                .await
                .unwrap();
                let params = json!({"plugin":"fx-ui","values":{},"expect_rev":value,"surface":"activity","id":"checklist","visible":true});
                let result = ops.call(&ctx, &mut host, op, params).await;
                // A valid nonzero revision reaches the CAS check; invalid wire numbers must fail validation.
                let valid = result
                    .as_ref()
                    .map_or_else(|e| e.code == Code::Conflict, |_| true);
                assert_eq!(valid, accepted, "{op}: {row}");
            }
        } else if field == "ttlS" {
            let (_dir, ctx, mut host, ops) = fixture();
            ops.call(
                &ctx,
                &mut host,
                "plugin.enable",
                json!({"id":"fx-ui","grant":true}),
            )
            .await
            .unwrap();
            host.ttl = value;
            let result = ops.call(&ctx, &mut host, "plugin.ui.render", json!({"plugin":"fx-ui","surface":"activity","id":"checklist","context":{"route":"overview","theme":"light"}})).await;
            assert_eq!(result.is_ok(), accepted, "{row}");
            if accepted {
                assert_eq!(result.unwrap()["ttlS"].as_f64(), host.ttl.as_f64(), "{row}");
            }
        } else {
            let node = if field == "level" {
                json!({"type":"heading","text":"Ready","level":value})
            } else {
                let mut n = json!({"type":"meter","label":"Ready","usedPct":50});
                n[field] = value.clone();
                n
            };
            let result = pacer_plugin_ops::ui::parse(node, false);
            assert_eq!(result.is_ok(), accepted, "{row}");
            if accepted {
                assert_eq!(result.unwrap()[field].as_f64(), value.as_f64(), "{row}");
            }
        }
    }
}

/// Enabling names the skills a plugin adds, records the names the person agreed to, and asks again for a new one.
#[tokio::test]
async fn enable_asks_for_skills_by_name_like_typescript() {
    let (_dir, ctx, mut host, ops) = fixture();
    let skills = |names: &[&str]| json!({"id":"fx-ui","version":"1.0.0","publisher":"fixture","host":">=1.13.0","capabilities":[],"contributes":{"agentSkill":{"skills":names.iter().map(|name| json!({"name":name,"description":"d","file":format!("{name}.md")})).collect::<Vec<_>>()}}});
    host.entries[0].manifest = Some(skills(&["review", "design"]));
    let enable = |grant: bool| json!({"id":"fx-ui","grant":grant});
    assert_eq!(
        ops.call(&ctx, &mut host, "plugin.enable", json!({"id":"fx-ui"}))
            .await
            .unwrap(),
        json!({"id":"fx-ui","state":"needs_grant","needs":[],"agentSkills":["design","review"]})
    );
    ops.call(&ctx, &mut host, "plugin.enable", enable(true))
        .await
        .unwrap();
    let recorded = || {
        pacer_plugin_ops::public_config(&ctx).unwrap()["installed"]["fx-ui"]["agentSkills"].clone()
    };
    assert_eq!(recorded(), json!(["design", "review"]));
    // A new name asks again; dropping one does not and re-records the shorter list.
    host.entries[0].manifest = Some(skills(&["design", "review", "more"]));
    host.entries[0].state = "needs_grant".into();
    assert_eq!(
        ops.call(&ctx, &mut host, "plugin.enable", json!({"id":"fx-ui"}))
            .await
            .unwrap()["agentSkills"],
        json!(["design", "more", "review"])
    );
    host.entries[0].manifest = Some(skills(&["design"]));
    host.entries[0].state = "idle".into();
    assert_eq!(
        ops.call(&ctx, &mut host, "plugin.enable", json!({"id":"fx-ui"}))
            .await
            .unwrap()["state"],
        "idle"
    );
    assert_eq!(recorded(), json!(["design"]));
}

/// Enabling names the canvas kind a check plugin checks, records it, and asks again when an update adds one.
#[tokio::test]
async fn enable_asks_for_canvas_checks_by_kind_like_typescript() {
    let (_dir, ctx, mut host, ops) = fixture();
    let checker = |kind: Option<&str>| {
        let mut m = json!({"id":"fx-ui","version":"1.0.0","publisher":"fixture","host":">=1.13.0","capabilities":[],"contributes":{}});
        if let Some(kind) = kind {
            m["contributes"]["canvasCheck"] = json!({"kind":{"id":kind,"title":"Kind"}});
        }
        m
    };
    host.entries[0].manifest = Some(checker(Some("design")));
    assert_eq!(
        ops.call(&ctx, &mut host, "plugin.enable", json!({"id":"fx-ui"}))
            .await
            .unwrap(),
        json!({"id":"fx-ui","state":"needs_grant","needs":[],"canvasChecks":["design"]})
    );
    ops.call(
        &ctx,
        &mut host,
        "plugin.enable",
        json!({"id":"fx-ui","grant":true}),
    )
    .await
    .unwrap();
    assert_eq!(
        pacer_plugin_ops::public_config(&ctx).unwrap()["installed"]["fx-ui"]["canvasChecks"],
        json!(["design"])
    );
    // Another kind asks again.
    host.entries[0].manifest = Some(checker(Some("other")));
    host.entries[0].state = "needs_grant".into();
    assert_eq!(
        ops.call(&ctx, &mut host, "plugin.enable", json!({"id":"fx-ui"}))
            .await
            .unwrap()["canvasChecks"],
        json!(["other"])
    );
    // A plugin enabled with nothing, then updated to add a check, asks too.
    let (_dir, ctx, mut host, ops) = fixture();
    host.entries[0].manifest = Some(checker(None));
    ops.call(
        &ctx,
        &mut host,
        "plugin.enable",
        json!({"id":"fx-ui","grant":true}),
    )
    .await
    .unwrap();
    host.entries[0].manifest = Some(checker(Some("design")));
    host.entries[0].state = "needs_grant".into();
    assert_eq!(
        ops.call(&ctx, &mut host, "plugin.enable", json!({"id":"fx-ui"}))
            .await
            .unwrap()["state"],
        "needs_grant"
    );
}

#[tokio::test]
async fn enable_disable_and_remove_pass_on_the_notes_core_wrote_about_plugin_skills() {
    let (_dir, ctx, mut host, ops) = fixture();
    let enable = json!({"id":"fx-ui","grant":true});
    // Nothing, null or something that is not a list of text: the answer is exactly what it was.
    for answer in [
        json!(null),
        json!({}),
        json!({"skillNotes":"no"}),
        json!({"skillNotes":[]}),
        json!({"skillNotes":[1,null]}),
    ] {
        host.changed = answer;
        let out = ops
            .call(&ctx, &mut host, "plugin.enable", enable.clone())
            .await
            .unwrap();
        assert_eq!(out.get("skillNotes"), None, "{out}");
    }
    let notes = json!({"skillNotes":["codex: kept /h/skills/fx-ui-design/SKILL.md: it already exists and pacer did not write it", 7, "second"]});
    host.changed = notes;
    let expected = json!([
        "codex: kept /h/skills/fx-ui-design/SKILL.md: it already exists and pacer did not write it",
        "second"
    ]);
    let out = ops
        .call(&ctx, &mut host, "plugin.enable", enable)
        .await
        .unwrap();
    assert_eq!(out["skillNotes"], expected);
    assert_eq!(out["state"], "idle");
    let out = ops
        .call(&ctx, &mut host, "plugin.disable", json!({"id":"fx-ui"}))
        .await
        .unwrap();
    assert_eq!(out["skillNotes"], expected);
    let out = ops
        .call(&ctx, &mut host, "plugin.remove", json!({"id":"fx-ui"}))
        .await
        .unwrap();
    assert_eq!(out["skillNotes"], expected);
    assert_eq!(out["removed"], true);
}

#[tokio::test]
async fn a_render_that_a_change_overtook_is_not_kept() {
    let (_dir, ctx, mut host, ops) = fixture();
    let ops = std::sync::Arc::new(ops);
    ops.call(
        &ctx,
        &mut host,
        "plugin.enable",
        json!({"id":"fx-ui","grant":true}),
    )
    .await
    .unwrap();
    let p = json!({"plugin":"fx-ui","surface":"activity","id":"checklist","context":{"route":"overview","theme":"light"}});
    let again = ops.clone();
    host.during_render = Some(Box::new(move || again.invalidate("fx-ui", None)));
    ops.call(&ctx, &mut host, "plugin.ui.render", p.clone())
        .await
        .unwrap();
    host.during_render = None;
    host.calls.clear();
    ops.call(&ctx, &mut host, "plugin.ui.render", p.clone())
        .await
        .unwrap();
    assert!(
        host.calls.contains(&"ui.render".into()),
        "rendered again, not served from cache"
    );
    host.calls.clear();
    ops.call(&ctx, &mut host, "plugin.ui.render", p)
        .await
        .unwrap();
    assert!(
        host.calls.is_empty(),
        "a render that nothing overtook is cached"
    );
}

/// A bundled plugin that is off by default is turned on with its canvas kind, never with plugin.enable, as in TypeScript.
#[tokio::test]
async fn enable_refuses_a_plugin_that_is_off_by_default_like_typescript() {
    let (_dir, ctx, mut host, ops) = fixture();
    host.entries[0].bundled = true;
    host.entries[0].off_by_default = true;
    let before = std::fs::read_to_string(ctx.pacer_home.join("strategy.yaml")).unwrap();
    // A refused manifest is refused the same way first: TypeScript checks off-by-default before the state.
    for (state, grant) in [
        ("disabled", false),
        ("disabled", true),
        ("refused", false),
        ("refused", true),
    ] {
        host.entries[0].state = state.into();
        host.entries[0].error = (state == "refused").then(|| "manifest is invalid".into());
        let error = ops
            .call(
                &ctx,
                &mut host,
                "plugin.enable",
                json!({"id":"fx-ui","grant":grant}),
            )
            .await
            .unwrap_err();
        assert_eq!(error.code, Code::NotAllowed, "{state}");
        assert!(
            error
                .message
                .contains("canvas kind it serves, not with plugin enable")
        );
        assert_eq!(
            error.hint.as_deref(),
            Some("Run pacer canvas kinds, then pacer canvas enable <kind> in your own terminal.")
        );
    }
    assert_eq!(
        std::fs::read_to_string(ctx.pacer_home.join("strategy.yaml")).unwrap(),
        before
    );
    // The snapshot Core sends carries the flag; an older snapshot without it is a plugin that is not off by default.
    let entry: Entry = serde_json::from_value(json!({"id":"a","manifest":null,"bundled":true,"offByDefault":true,"grant":null,"state":"disabled","error":null,"pid":null,"served":[],"protocol":null,"restarts":0})).unwrap();
    assert!(entry.off_by_default);
}

/// The canvas kind's enable lets a bundled plugin that is off by default through, and records
/// its grant (TypeScript `registry.enable(ctx, id, true)`), while plugin.enable refuses it.
#[tokio::test]
async fn enable_for_kind_grants_a_plugin_that_is_off_by_default() {
    let (_dir, ctx, mut host, ops) = fixture();
    host.entries[0].bundled = true;
    host.entries[0].off_by_default = true;
    host.entries[0].state = "disabled".into();
    let refused = ops
        .call(
            &ctx,
            &mut host,
            "plugin.enable",
            json!({"id":"fx-ui","grant":true}),
        )
        .await
        .unwrap_err();
    assert_eq!(refused.code, Code::NotAllowed);
    let out = ops.enable_for_kind(&ctx, &mut host, "fx-ui").await.unwrap();
    assert_eq!(out["id"], "fx-ui");
    let config = fs::read_to_string(ctx.pacer_home.join("strategy.yaml")).unwrap();
    assert!(config.contains("fx-ui"), "the grant is recorded: {config}");
    assert!(config.contains("# keep me"));
}
