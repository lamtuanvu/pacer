#![allow(clippy::unwrap_used, clippy::expect_used, clippy::result_large_err)]
//! S6.W10: workflows contributed by plugins from outside the repository, synced from a
//! fixture plugin (a `/bin/sh` program in a temporary home) through the real registry host.
//! The plugin's definitions are untrusted data; nothing here touches an installed plugin.
use pacer_foundation::{Ctx, api::Code};
use pacer_plugin_ops::config::edit_config;
use pacer_plugin_registry::{Host, HostConfig};
use pacer_workflow::{
    defs,
    plugin_store::{self, MAX_STORED_PER_PLUGIN},
    plugins::{self, SyncOutcome},
};
use serde_json::{Value, json};
use std::{collections::HashMap, fs, os::unix::fs::PermissionsExt, path::PathBuf, sync::Arc};

const SCRIPT: &str = r#"#!/bin/sh
mode=$(cat mode 2>/dev/null)
reply() { printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$1" "$2"; }
while IFS= read -r line; do
  case "$line" in *'"method":"$/cancel"'*) continue;; esac
  id=$(printf '%s' "$line" | grep -o '"id":[0-9][0-9]*' | head -1 | cut -d: -f2)
  case "$line" in
    *'"method":"plugin.hello"'*)
      reply "$id" "{\"id\":\"$PACER_PLUGIN_ID\",\"version\":\"1.0.0\",\"protocol\":\"$PACER_PLUGIN_PROTOCOL\",\"contributes\":[]}";;
    *'"method":"workflow.definitions"'*)
      [ "$mode" = die ] && exit 3
      [ "$mode" = slow ] && sleep 1
      [ "$mode" = garbage ] && { reply "$id" '{"nope":1}'; continue; }
      after=$(printf '%s' "$line" | grep -o '"after":"[^"]*"' | cut -d'"' -f4)
      reply "$id" "$(cat "page-${after:-0}.json")";;
    *) reply "$id" '{}';;
  esac
done
"#;

fn flow(id: &str, version: u32, prompt: &str) -> String {
    format!(
        "id: {id}\nversion: {version}\nentry: a\nsteps:\n  a:\n    type: agent\n    kind: debug\n    prompt: {prompt}\n  done:\n    type: end\nedges:\n  - from: a\n    to: done\n"
    )
}

fn page(name: &str, version: u32, source: &str, prompts: Value, next: Option<&str>) -> Value {
    let mut page = json!({"workflows": [{"name": name, "version": version, "source": source, "prompts": prompts}]});
    if let Some(next) = next {
        page["next"] = json!(next);
    }
    page
}

struct Fx {
    _tmp: tempfile::TempDir,
    ctx: Ctx,
    host: Arc<Host>,
}

impl Fx {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().canonicalize().unwrap();
        let pacer_home = home.join("pacer-home");
        fs::create_dir_all(&pacer_home).unwrap();
        fs::set_permissions(&pacer_home, fs::Permissions::from_mode(0o700)).unwrap();
        let env = HashMap::from([("PATH".to_owned(), "/usr/bin:/bin".to_owned())]);
        let ctx = Ctx::with(home, pacer_home, env, 1.0);
        fs::write(
            ctx.pacer_home.join("strategy.yaml"),
            "planner: claude-code\naccounts:\n  claude: {kind: claude}\nrunners:\n  claude-code: {}\n",
        )
        .unwrap();
        let host = Host::serving(HostConfig::from_ctx(&ctx, None, true));
        Self {
            _tmp: tmp,
            ctx,
            host,
        }
    }

    /// Installs plugin `id` declaring `names`, with the given pages (`page-0.json` ...).
    fn install(&self, id: &str, names: &[&str], pages: &[Value]) -> PathBuf {
        let root = self.ctx.pacer_home.join("plugins");
        fs::create_dir_all(&root).unwrap();
        fs::set_permissions(&root, fs::Permissions::from_mode(0o755)).unwrap();
        let dir = root.join(id);
        fs::create_dir_all(&dir).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
        let workflow: serde_json::Map<String, Value> =
            names.iter().map(|n| ((*n).to_owned(), json!({}))).collect();
        let manifest = json!({
            "id": id, "version": "1.0.0", "publisher": "fixture", "host": ">=1.13.0",
            "tier": "free", "reentrant": false, "entry": "run.sh",
            "capabilities": [{"name": "log"}],
            "contributes": {"workflow": workflow}
        });
        let write = |name: &str, text: &str, mode: u32| {
            fs::write(dir.join(name), text).unwrap();
            fs::set_permissions(dir.join(name), fs::Permissions::from_mode(mode)).unwrap();
        };
        write("pacer-plugin.json", &manifest.to_string(), 0o644);
        write("run.sh", SCRIPT, 0o755);
        for (n, p) in pages.iter().enumerate() {
            let name = if n == 0 {
                "page-0.json".to_owned()
            } else {
                format!("page-{n}.json")
            };
            write(&name, &p.to_string(), 0o644);
        }
        dir
    }

    fn grant(&self, id: &str, names: &[&str]) {
        let grant = json!({"version": "1.0.0", "capabilities": ["log"], "surfaces": [],
            "policy": false, "workflows": names, "mcpTools": []});
        edit_config(&self.ctx, id, Some(false), Some(Some(grant))).unwrap();
    }

    fn disable(&self, id: &str) {
        edit_config(&self.ctx, id, Some(true), None).unwrap();
    }

    fn rows(&self) -> Vec<Value> {
        defs::with_store(&self.ctx, |db| defs::list_definitions(db)).unwrap()
    }

    fn row(&self, id: &str) -> Option<Value> {
        self.rows().into_iter().find(|r| r["id"] == id)
    }

    fn log(&self, id: &str) -> String {
        let dir = self.ctx.pacer_home.join("logs").join("plugins");
        fs::read_dir(&dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with(id))
            .map(|e| fs::read_to_string(e.path()).unwrap_or_default())
            .collect()
    }

    async fn sync(&self, id: &str) -> SyncOutcome {
        plugins::sync_plugin(&self.ctx, &self.host, id).await
    }
}

#[tokio::test]
async fn a_valid_definition_is_listed_and_an_invalid_one_is_a_diagnostic() {
    let fx = Fx::new();
    let good = flow("fx-flows/good", 1, "prompts/do.md");
    let bad =
        "id: fx-flows/bad\nversion: 1\nentry: ghost\nsteps:\n  a:\n    type: bogus\nedges: []\n";
    fx.install(
        "fx-flows",
        &["good", "bad"],
        &[
            page("bad", 1, bad, json!({}), Some("1")),
            page(
                "good",
                1,
                &good,
                json!({"prompts/do.md": "Do the thing."}),
                None,
            ),
        ],
    );
    fx.grant("fx-flows", &["good", "bad"]);
    assert_eq!(fx.sync("fx-flows").await, SyncOutcome::Done);
    let row = fx.row("fx-flows/good").expect("good is listed");
    assert_eq!(row["origin"], "plugin:fx-flows@1.0.0");
    assert_eq!(row["disabled"], false);
    assert_eq!(row["invalid"], false);
    assert!(
        fx.row("fx-flows/bad").is_none(),
        "the invalid one is not stored"
    );
    assert!(
        fx.log("fx-flows").contains("invalid workflow 'bad'"),
        "{}",
        fx.log("fx-flows")
    );
    let prompts = defs::with_store(&fx.ctx, |db| defs::prompts_of(db, "fx-flows/good", 1)).unwrap();
    assert_eq!(prompts["prompts/do.md"], "Do the thing.");
    // A second sync of the same text changes nothing.
    fx.sync("fx-flows").await;
    assert_eq!(
        fx.rows()
            .iter()
            .filter(|r| r["id"] == "fx-flows/good")
            .count(),
        1
    );
    fx.host.shutdown().await;
}

#[tokio::test]
async fn a_disabled_plugin_is_disabled_and_cannot_start() {
    let fx = Fx::new();
    let good = flow("fx-flows/good", 1, "inline prompt");
    fx.install(
        "fx-flows",
        &["good"],
        &[page("good", 1, &good, json!({}), None)],
    );
    fx.grant("fx-flows", &["good"]);
    fx.sync("fx-flows").await;
    plugins::assert_definition_startable(&fx.ctx, &fx.host, "fx-flows/good@1").unwrap();

    fx.disable("fx-flows");
    plugins::reconcile_flags(&fx.ctx, &fx.host).await.unwrap();
    assert_eq!(fx.row("fx-flows/good").unwrap()["disabled"], true);
    let refused =
        plugins::assert_definition_startable(&fx.ctx, &fx.host, "fx-flows/good").unwrap_err();
    assert_eq!(refused.code, Code::NotAllowed);
    assert!(
        refused.message.contains("plugin 'fx-flows' is disabled"),
        "{}",
        refused.message
    );

    // Enabled again: the next reconcile clears the flag and the start is allowed.
    fx.grant("fx-flows", &["good"]);
    plugins::reconcile_flags(&fx.ctx, &fx.host).await.unwrap();
    assert_eq!(fx.row("fx-flows/good").unwrap()["disabled"], false);
    plugins::assert_definition_startable(&fx.ctx, &fx.host, "fx-flows/good").unwrap();

    // Removed: no plugin behind the origin.
    fs::remove_dir_all(fx.ctx.pacer_home.join("plugins/fx-flows")).unwrap();
    plugins::reconcile_flags(&fx.ctx, &fx.host).await.unwrap();
    assert_eq!(fx.row("fx-flows/good").unwrap()["disabled"], true);
    let gone =
        plugins::assert_definition_startable(&fx.ctx, &fx.host, "fx-flows/good@1").unwrap_err();
    assert!(gone.message.contains("is removed"), "{}", gone.message);
    fx.host.shutdown().await;
}

#[tokio::test]
async fn a_grant_that_lapses_disables_the_definitions() {
    let fx = Fx::new();
    let good = flow("fx-flows/good", 1, "inline");
    fx.install(
        "fx-flows",
        &["good"],
        &[page("good", 1, &good, json!({}), None)],
    );
    fx.grant("fx-flows", &["good"]);
    fx.sync("fx-flows").await;
    fx.grant("fx-flows", &[]);
    plugins::reconcile_flags(&fx.ctx, &fx.host).await.unwrap();
    assert_eq!(fx.row("fx-flows/good").unwrap()["disabled"], true);
    assert_eq!(
        plugins::assert_definition_startable(&fx.ctx, &fx.host, "fx-flows/good")
            .unwrap_err()
            .code,
        Code::NotAllowed
    );
    fx.host.shutdown().await;
}

#[tokio::test]
async fn a_failing_plugin_stores_nothing_and_never_panics() {
    for mode in ["die", "garbage"] {
        let fx = Fx::new();
        let good = flow("fx-flows/good", 1, "inline");
        let dir = fx.install(
            "fx-flows",
            &["good"],
            &[page("good", 1, &good, json!({}), None)],
        );
        fs::write(dir.join("mode"), mode).unwrap();
        fx.grant("fx-flows", &["good"]);
        assert_eq!(fx.sync("fx-flows").await, SyncOutcome::Done);
        assert!(fx.row("fx-flows/good").is_none(), "{mode}");
        assert!(
            fx.log("fx-flows").contains("workflow.definitions"),
            "{mode}: {}",
            fx.log("fx-flows")
        );
        fx.host.shutdown().await;
    }
}

#[tokio::test]
async fn a_plugin_cannot_take_a_built_in_or_hand_added_id() {
    let fx = Fx::new();
    // The namespace of the bundled workflows is closed to outside plugins.
    let spoof = flow("pacer-dev/feature", 99, "inline");
    fx.install(
        "pacer-dev",
        &["feature"],
        &[page("feature", 99, &spoof, json!({}), None)],
    );
    fx.grant("pacer-dev", &["feature"]);
    fx.sync("pacer-dev").await;
    assert!(
        fx.rows()
            .iter()
            .all(|r| !(r["id"] == "pacer-dev/feature" && r["version"] == 99)),
        "{:?}",
        fx.rows()
    );
    assert!(fx.log("pacer-dev").contains("built-in workflow namespace"));

    // An id the person added by hand is theirs.
    let mine = flow("fx-flows/mine", 1, "hand written");
    defs::with_store(&fx.ctx, |db| {
        let checked = pacer_workflow::validate::check_source(&mine);
        defs::add_definition(db, &checked.def.unwrap(), &mine, 1.0)
    })
    .unwrap();
    let theirs = flow("fx-flows/mine", 2, "plugin text");
    fx.install(
        "fx-flows",
        &["mine"],
        &[page("mine", 2, &theirs, json!({}), None)],
    );
    fx.grant("fx-flows", &["mine"]);
    fx.sync("fx-flows").await;
    assert!(
        fx.row("fx-flows/mine")
            .is_some_and(|r| r["origin"] == "manual")
    );
    assert_eq!(
        fx.rows()
            .iter()
            .filter(|r| r["id"] == "fx-flows/mine")
            .count(),
        1
    );
    assert!(
        fx.log("fx-flows").contains("already held by origin manual"),
        "{}",
        fx.log("fx-flows")
    );
    fx.host.shutdown().await;
}

#[tokio::test]
async fn a_stored_version_is_immutable_unless_it_no_longer_validates() {
    let fx = Fx::new();
    let v1 = flow("fx-flows/good", 1, "first");
    fx.install(
        "fx-flows",
        &["good"],
        &[page("good", 1, &v1, json!({}), None)],
    );
    fx.grant("fx-flows", &["good"]);
    fx.sync("fx-flows").await;
    // The plugin now offers other text under the same version: refused.
    let v1b = flow("fx-flows/good", 1, "second");
    fx.install(
        "fx-flows",
        &["good"],
        &[page("good", 1, &v1b, json!({}), None)],
    );
    fx.sync("fx-flows").await;
    let source = defs::with_store(&fx.ctx, |db| {
        Ok(plugin_store::row_by_ref(db, "fx-flows/good@1")?
            .unwrap()
            .source)
    })
    .unwrap();
    assert!(source.contains("first"));
    assert!(fx.log("fx-flows").contains("different source"));
    // A stored text that stopped validating is replaced.
    defs::with_store(&fx.ctx, |db| {
        db.execute(
            "UPDATE workflow_defs SET source = 'not: [a workflow' WHERE id = 'fx-flows/good'",
            [],
        )
        .unwrap();
        Ok(())
    })
    .unwrap();
    fx.sync("fx-flows").await;
    let source = defs::with_store(&fx.ctx, |db| {
        Ok(plugin_store::row_by_ref(db, "fx-flows/good@1")?
            .unwrap()
            .source)
    })
    .unwrap();
    assert!(source.contains("second"));
    fx.host.shutdown().await;
}

#[tokio::test]
async fn the_bundled_rows_the_typescript_service_seeded_are_adopted_and_never_disabled() {
    let fx = Fx::new();
    defs::with_store(&fx.ctx, |db| {
        db.execute(
            "UPDATE workflow_defs SET origin = 'plugin:pacer-dev@0.1.0', disabled = 1 WHERE origin = 'bundled'",
            [],
        )
        .unwrap();
        Ok(())
    })
    .unwrap();
    plugins::reconcile_flags(&fx.ctx, &fx.host).await.unwrap();
    let rows = fx.rows();
    assert!(!rows.is_empty());
    for row in rows.iter().filter(|r| {
        r["id"]
            .as_str()
            .is_some_and(|i| i.starts_with("pacer-dev/"))
    }) {
        assert_eq!(row["origin"], "bundled", "{row}");
        assert_eq!(row["disabled"], false, "{row}");
    }
}

#[tokio::test]
async fn one_plugin_cannot_store_without_bound() {
    let fx = Fx::new();
    let pages: Vec<Value> = Vec::new();
    fx.install("fx-flows", &["good"], &pages);
    fx.grant("fx-flows", &["good"]);
    let origin = plugin_store::origin_of("fx-flows", "1.0.0");
    defs::with_store(&fx.ctx, |db| {
        for version in 1..=(MAX_STORED_PER_PLUGIN + 1) {
            let source = flow("fx-flows/good", version as u32, "x");
            let def = pacer_workflow::validate::check_source(&source).def.unwrap();
            let stored = plugin_store::store(
                db,
                &plugin_store::Incoming {
                    plugin_id: "fx-flows",
                    origin: &origin,
                    def: &def,
                    id: "fx-flows/good",
                    version,
                    source: &source,
                    prompts: &Default::default(),
                },
                1.0,
            )?;
            if version <= MAX_STORED_PER_PLUGIN {
                assert_eq!(stored, plugin_store::Stored::Created);
            } else {
                assert!(
                    matches!(stored, plugin_store::Stored::Refused(_)),
                    "{stored:?}"
                );
            }
        }
        Ok(())
    })
    .unwrap();
}

fn item(value: Value) -> pacer_plugin_workflow_protocol::WorkflowDefinitionsResultWorkflowsItem {
    serde_json::from_value(value).unwrap()
}

fn declared(names: &[&str]) -> std::collections::HashSet<String> {
    names.iter().map(|n| (*n).to_owned()).collect()
}

#[test]
fn an_offered_definition_is_checked_completely() {
    let ok = flow("fx-flows/good", 1, "prompts/a.md");
    let make = |source: &str, prompts: Value, version: u32, name: &str| {
        item(json!({"name": name, "version": version, "source": source, "prompts": prompts}))
    };
    let d = declared(&["good"]);
    let prompts = json!({"prompts/a.md": "text"});
    assert!(plugins::check_item("fx-flows", &d, &make(&ok, prompts.clone(), 1, "good")).is_ok());
    let err = |r: Result<plugins::Accepted, String>| r.unwrap_err();
    // Not declared.
    assert!(
        err(plugins::check_item(
            "fx-flows",
            &declared(&[]),
            &make(&ok, prompts.clone(), 1, "good")
        ))
        .contains("not declared")
    );
    // Version of the offer differs from the source.
    assert!(
        err(plugins::check_item(
            "fx-flows",
            &d,
            &make(&ok, prompts.clone(), 2, "good")
        ))
        .contains("does not match source version")
    );
    // Another plugin's namespace, and a name that differs from the id.
    let other = flow("elsewhere/good", 1, "prompts/a.md");
    assert!(
        err(plugins::check_item(
            "fx-flows",
            &d,
            &make(&other, prompts.clone(), 1, "good")
        ))
        .contains("outside plugin namespace")
    );
    let renamed = flow("fx-flows/other", 1, "prompts/a.md");
    assert!(
        err(plugins::check_item(
            "fx-flows",
            &d,
            &make(&renamed, prompts.clone(), 1, "good")
        ))
        .contains("does not match declared name")
    );
    // A referenced prompt that is not supplied.
    assert!(
        err(plugins::check_item(
            "fx-flows",
            &d,
            &make(&ok, json!({}), 1, "good")
        ))
        .contains("missing prompt")
    );
    // A path out of the definition, as a key and as a reference.
    assert!(
        err(plugins::check_item(
            "fx-flows",
            &d,
            &make(
                &ok,
                json!({"prompts/a.md": "x", "../escape.md": "x"}),
                1,
                "good"
            )
        ))
        .contains("plain relative path")
    );
    assert!(
        err(plugins::check_item(
            "fx-flows",
            &d,
            &make(&ok, json!({"/etc/passwd": "x"}), 1, "good")
        ))
        .contains("plain relative path")
    );
    let traversal = flow("fx-flows/good", 1, "../../secret.md");
    assert!(
        err(plugins::check_item(
            "fx-flows",
            &d,
            &make(&traversal, json!({"../../secret.md": "x"}), 1, "good")
        ))
        .contains("plain relative path")
    );
    // Sizes.
    // The wire type refuses a prompt of more than 65536 characters; a shorter one of more
    // bytes is refused here.
    let wire = json!({"name": "good", "version": 1, "source": ok, "prompts": {"prompts/a.md": "x".repeat(65_537)}});
    assert!(
        serde_json::from_value::<
            pacer_plugin_workflow_protocol::WorkflowDefinitionsResultWorkflowsItem,
        >(wire)
        .is_err()
    );
    let heavy = "é".repeat(plugins::PROMPT_MAX_BYTES / 2 + 1);
    assert!(
        err(plugins::check_item(
            "fx-flows",
            &d,
            &make(&ok, json!({"prompts/a.md": heavy}), 1, "good")
        ))
        .contains("exceeds")
    );
    let wide = "é".repeat(plugins::SOURCE_MAX_BYTES / 2 + 1);
    assert!(
        err(plugins::check_item(
            "fx-flows",
            &d,
            &make(&format!("# {wide}\n{ok}"), prompts.clone(), 1, "good")
        ))
        .contains("source exceeds")
    );
    // A schema error is reported with its path.
    let broken =
        "id: fx-flows/good\nversion: 1\nentry: ghost\nsteps:\n  a:\n    type: bogus\nedges: []\n";
    assert!(
        err(plugins::check_item(
            "fx-flows",
            &d,
            &make(broken, json!({}), 1, "good")
        ))
        .starts_with("invalid workflow 'good'")
    );
}

#[test]
fn a_reply_over_the_cap_does_not_fit() {
    assert!(plugins::reply_fits(&json!({"workflows": []})));
    let big = json!({"workflows": [{"source": "x".repeat(plugins::REPLY_MAX_BYTES)}]});
    assert!(!plugins::reply_fits(&big));
}

fn seed_typescript_home(fx: &Fx) {
    defs::with_store(&fx.ctx, |_| Ok(())).unwrap();
    let db = rusqlite::Connection::open(fx.ctx.pacer_home.join("state/tasks.db")).unwrap();
    db.execute(
        "UPDATE workflow_defs SET origin = 'plugin:pacer-dev@0.1.0', disabled = 1, invalid = 1 WHERE origin = 'bundled'",
        [],
    )
    .unwrap();
    db.execute(
        "INSERT INTO workflow_defs(id, version, source, def, added_at, origin, disabled, invalid) VALUES ('pacer-dev/old', 1, 'x', '{}', 1, 'plugin:pacer-dev@0.1.0', 1, 0)",
        [],
    )
    .unwrap();
}

#[tokio::test]
async fn built_ins_start_before_any_sync_and_with_a_failing_registry() {
    for broken in [false, true] {
        let fx = Fx::new();
        seed_typescript_home(&fx);
        if broken {
            // The registry cannot even list plugins.
            fs::write(
                fx.ctx.pacer_home.join("strategy.yaml"),
                "plugins: [not, a, map\n",
            )
            .unwrap();
        }
        // No sync, no reconcile: the first store open adopts the rows.
        let rows = fx.rows();
        let feature = rows
            .iter()
            .find(|r| r["id"] == "pacer-dev/feature")
            .expect("a bundled workflow");
        assert_eq!(feature["origin"], "bundled", "{feature}");
        assert_eq!(feature["disabled"], false);
        assert_eq!(
            feature["invalid"], false,
            "an identical text is valid again"
        );
        plugins::assert_definition_startable(&fx.ctx, &fx.host, "pacer-dev/feature").unwrap();
        // An older version the bundled set no longer carries stays put.
        let old = fx.row("pacer-dev/old").unwrap();
        assert_eq!(old["origin"], "plugin:pacer-dev@0.1.0");
        fx.host.shutdown().await;
    }
}

#[tokio::test]
async fn adopting_twice_changes_nothing_the_second_time() {
    let fx = Fx::new();
    seed_typescript_home(&fx);
    let bundled = |rows: Vec<Value>| -> Vec<Value> {
        rows.into_iter()
            .filter(|r| r["origin"] == "bundled")
            .collect()
    };
    let first = bundled(fx.rows());
    plugins::reconcile_flags(&fx.ctx, &fx.host).await.unwrap();
    let again = defs::with_store(&fx.ctx, |db| plugin_store::adopt_legacy_bundled(db)).unwrap();
    assert_eq!(again, 0);
    let second = bundled(fx.rows());
    assert_eq!(first, second);
    assert_eq!(second.len(), 5, "{second:?}");
    fx.host.shutdown().await;
}

#[tokio::test]
async fn a_disable_during_a_slow_sync_wins() {
    let fx = Fx::new();
    let v1 = flow("fx-flows/good", 1, "one");
    let dir = fx.install(
        "fx-flows",
        &["good"],
        &[page("good", 1, &v1, json!({}), None)],
    );
    fx.grant("fx-flows", &["good"]);
    fx.sync("fx-flows").await;
    assert_eq!(fx.row("fx-flows/good").unwrap()["disabled"], false);
    // A second version arrives slowly; the plugin is disabled while the page is in flight.
    let v2 = flow("fx-flows/good", 2, "two");
    fs::write(
        dir.join("page-0.json"),
        page("good", 2, &v2, json!({}), None).to_string(),
    )
    .unwrap();
    fs::write(dir.join("mode"), "slow").unwrap();
    let (ctx, host) = (fx.ctx.clone(), Arc::clone(&fx.host));
    let task = tokio::spawn(async move { plugins::sync_plugin(&ctx, &host, "fx-flows").await });
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    fx.disable("fx-flows");
    plugins::disable_plugin(&fx.ctx, "fx-flows").await.unwrap();
    task.await.unwrap();
    for row in fx.rows().iter().filter(|r| r["id"] == "fx-flows/good") {
        assert_eq!(row["disabled"], true, "{row}");
    }
    fx.host.shutdown().await;
}

#[test]
fn a_leftover_older_version_makes_a_store_open_take_no_write_lock() {
    let fx = Fx::new();
    defs::with_store(&fx.ctx, |_| Ok(())).unwrap();
    let path = fx.ctx.pacer_home.join("state/tasks.db");
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute(
        "INSERT INTO workflow_defs(id, version, source, def, added_at, origin, disabled, invalid) VALUES ('pacer-dev/old', 1, 'x', '{}', 1, 'plugin:pacer-dev@0.1.0', 1, 0)",
        [],
    )
    .unwrap();
    // Another connection holds the write lock; adoption must neither wait for it nor write.
    let holder = rusqlite::Connection::open(&path).unwrap();
    holder.execute_batch("BEGIN IMMEDIATE").unwrap();
    let probe = rusqlite::Connection::open(&path).unwrap();
    probe
        .busy_timeout(std::time::Duration::from_millis(0))
        .unwrap();
    assert_eq!(plugin_store::adopt_legacy_bundled(&probe).unwrap(), 0);
    holder.execute_batch("ROLLBACK").unwrap();
}

/// A step layer that must never be reached: the start gate refuses before any run exists.
struct NoTasks;

impl pacer_workflow::run::StepTasks for NoTasks {
    fn delegate(
        &self,
        _: &Ctx,
        _: pacer_workflow::run::StepDelegation,
    ) -> Result<Value, pacer_foundation::api::CoreError> {
        panic!("a refused start delegated a step")
    }
    fn stop(&self, _: &Ctx, _: &str) -> Result<(), pacer_foundation::api::CoreError> {
        panic!("a refused start stopped a task")
    }
    fn new_task_id(&self, _: &Ctx) -> String {
        panic!("a refused start named a task")
    }
}

fn start(fx: &Fx, workflow: &str) -> pacer_foundation::api::CoreError {
    let input = pacer_workflow::run::service::StartInput {
        workflow: workflow.into(),
        repo: "/nonexistent/repo".into(),
        brief: "brief".into(),
        ..Default::default()
    };
    pacer_workflow::run::service::start_run(&fx.ctx, &NoTasks, &fx.host, &input).unwrap_err()
}

fn no_runs(fx: &Fx) -> bool {
    pacer_workflow::run::service::list(&fx.ctx, None)
        .unwrap()
        .as_array()
        .unwrap()
        .is_empty()
}

#[tokio::test]
async fn run_start_refuses_a_disabled_plugin_definition_before_a_run_exists() {
    let fx = Fx::new();
    let good = flow("fx-flows/good", 1, "inline prompt");
    fx.install(
        "fx-flows",
        &["good"],
        &[page("good", 1, &good, json!({}), None)],
    );
    fx.grant("fx-flows", &["good"]);
    fx.sync("fx-flows").await;
    fx.disable("fx-flows");
    plugins::reconcile_flags(&fx.ctx, &fx.host).await.unwrap();
    let refused = start(&fx, "fx-flows/good");
    assert_eq!(refused.code, Code::NotAllowed);
    assert!(
        refused.message.contains("plugin 'fx-flows' is disabled"),
        "{}",
        refused.message
    );
    assert!(no_runs(&fx));
    fx.host.shutdown().await;
}

#[tokio::test]
async fn run_start_refuses_an_invalid_definition_before_a_run_exists() {
    let fx = Fx::new();
    let source = flow("hand/flow", 1, "inline prompt");
    let checked = pacer_workflow::validate::check_source(&source);
    defs::with_store(&fx.ctx, |db| {
        defs::add_definition(db, checked.def.as_ref().unwrap(), &source, 1.0)?;
        db.execute(
            "UPDATE workflow_defs SET invalid = 1 WHERE id = 'hand/flow'",
            [],
        )
        .map_err(|e| pacer_foundation::api::CoreError::new(Code::Internal, e.to_string()))
    })
    .unwrap();
    let refused = start(&fx, "hand/flow");
    assert_eq!(refused.code, Code::NotAllowed);
    assert_eq!(refused.message, "workflow 'hand/flow@1' is invalid");
    assert!(no_runs(&fx));
    fx.host.shutdown().await;
}
