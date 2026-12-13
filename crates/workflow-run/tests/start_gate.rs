#![allow(clippy::unwrap_used, clippy::expect_used, clippy::result_large_err)]
//! S6.W10 and S6.W2: a run start refuses a disabled or invalid definition before a run
//! exists. The plugin is a fixture (a `/bin/sh` program in a temporary home); nothing here
//! touches an installed plugin.
use pacer_foundation::{Ctx, api::Code};
use pacer_plugin_ops::config::edit_config;
use pacer_plugin_registry::{Host, HostConfig};
use pacer_workflow::{
    defs,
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

    async fn sync(&self, id: &str) -> SyncOutcome {
        plugins::sync_plugin(&self.ctx, &self.host, id).await
    }
}

/// A step layer that must never be reached: the start gate refuses before any run exists.
struct NoTasks;

impl pacer_workflow_run::StepTasks for NoTasks {
    fn delegate(
        &self,
        _: &Ctx,
        _: pacer_workflow_run::StepDelegation,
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
    let input = pacer_workflow_run::service::StartInput {
        workflow: workflow.into(),
        repo: "/nonexistent/repo".into(),
        brief: "brief".into(),
        ..Default::default()
    };
    pacer_workflow_run::service::start_run(&fx.ctx, &NoTasks, &fx.host, &input).unwrap_err()
}

fn no_runs(fx: &Fx) -> bool {
    pacer_workflow_run::service::list(&fx.ctx, None)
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

#[tokio::test]
async fn reaching_a_choose_step_does_not_enable_a_disabled_plugin_definition() {
    let fx = Fx::new();
    let good = flow("fx-flows/good", 1, "inline prompt");
    fx.install(
        "fx-flows",
        &["good"],
        &[page("good", 1, &good, json!({}), None)],
    );
    fx.grant("fx-flows", &["good"]);
    fx.sync("fx-flows").await;
    let source = "id: picker\nversion: 1\nsteps:\n  choose:\n    type: choose_workflow\n    from: [fx-flows/good]\n  done:\n    type: end\nedges:\n  - [choose, done]\n";
    let checked = pacer_workflow::validate::check_source(source);
    defs::with_store(&fx.ctx, |db| {
        defs::add_definition(db, checked.def.as_ref().unwrap(), source, 1.0)?;
        pacer_workflow::plugin_store::set_plugin_disabled(db, "fx-flows", true)
    })
    .unwrap();
    let input = pacer_workflow_run::service::StartInput {
        workflow: "picker".into(),
        repo: fx.ctx.home.to_string_lossy().into_owned(),
        brief: "brief".into(),
        ..Default::default()
    };
    pacer_workflow_run::service::start_run(&fx.ctx, &NoTasks, &fx.host, &input).unwrap();
    let disabled = defs::with_store(&fx.ctx, |db| {
        pacer_workflow::plugin_store::row_by_ref(db, "fx-flows/good")
    })
    .unwrap()
    .unwrap()
    .disabled;
    assert!(disabled);
    fx.host.shutdown().await;
}
