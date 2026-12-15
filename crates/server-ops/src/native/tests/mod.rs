mod config_writes;
mod forward_golden;
use super::registry;

#[test]
fn forward_override_removes_only_selected_native_ops() {
    for name in [
        "strategy.list",
        "strategy.show",
        "strategy.use",
        "strategy.save",
        "strategy.remove",
        "strategy.preview",
        "executor.setup.models",
        "executor.setup.connect",
        "executor.setup.candidates",
        "strategy.build",
        "setup.init",
        "job.list",
        "job.get",
        "job.cancel",
        "routing.get",
        "routing.set",
        "runner.set",
        "runner.reorder",
        "runner.remove",
        "runner.settings.get",
        "runner.settings.save",
        "runner.models.get",
        "runner.models.set",
        "runner.models.set_many",
        "executor.models.available",
        "notifications.get",
        "notifications.set",
        "config.get",
        "config.set",
        "host.suggest",
        "host.list",
        "host.get",
        "host.add",
        "host.set",
        "host.remove",
        "host.repo.map",
        "host.account.add",
        "delegation.pause",
        "delegation.resume",
        "mode.hold",
        "mode.release",
        "limits.report",
        "limits.check",
        "routing.status",
        "routing.route",
        "task.retry_options",
        "task.request_review",
        "task.send",
        "task.stop",
        "task.review",
        "task.dismiss",
        "task.diff",
        "task.list",
        "task.get",
        "session.context",
        "snapshot.get",
        "version.get",
        "api.list",
        "api.describe",
        "machine.get",
        "machine.set",
        "machine.rotate",
        "files.search",
        "setup.check",
        "setup.health",
        "doctor.run",
        "onboarding.skip",
        "repo.list",
        "repo.add",
        "repo.remove",
        "project.messaging.get",
        "project.messaging.set",
        "project.messaging.remove",
        "project.strategy.list",
        "project.strategy.get",
        "project.strategy.set",
        "project.strategy.remove",
        "msg.inbox",
        "msg.log",
        "msg.read",
        "msg.policy",
        "tree.status",
        "msg.send",
        "msg.wait",
        "msg.confirm",
        "msg.close",
        "dispatch.config.get",
        "dispatch.tierTargets.get",
        "dispatch.tierTargets.set",
        "dispatch.tree",
        "dispatch.list",
        "dispatch.events",
        "dispatch.submit",
        "dispatch.child",
        "dispatch.wait",
        "dispatch.review",
        "dispatch.retry",
        "dispatch.answer",
        "dispatch.stop",
        "dispatch.dependencies",
        "dispatch.dependencies.waive",
        "dispatch.analytics",
        "dispatch.learning.reset",
        "dispatch.models",
        "dispatch.refresh",
        "dispatch.enforcement.consent",
        "dispatch.enforcement",
        "dispatch.enforcement.probe",
        "dispatch.enforcement.denied",
        "dispatch.preview",
        "dispatch.explain",
        "insights.summary",
        "discovery.set",
        "discovery.respond",
        "desktop.reconcile.status",
        "desktop.reconcile.request",
        "desktop.reconcile.cancel",
        "assistant.status",
        "assistant.settings.get",
        "assistant.settings.set",
        "assistant.candidates",
        "assistant.conversations",
        "assistant.conversation",
        "assistant.turn",
        "assistant.delete",
        "assistant.fork",
        "assistant.card.record",
        "assistant.card.refresh",
        "account.list",
        "account.signin",
        "desktop.update.status",
        "desktop.capture.targets",
    ] {
        assert!(registry("").get(name).is_some(), "{name}");
        assert!(registry(name).get(name).is_none(), "{name}");
    }
    // No registered-op gaps remain: dispatch.enforcement* and desktop.* are registered above.
    assert!(registry("").get("config.get").is_some());
    assert!(registry("config.get").get("config.get").is_none());
    assert!(registry("").get("activity.list").is_some());
    // Plugin ops need a door's Core channel: both doors use the service registry.
    assert!(registry("").get("plugin.install").is_none());
    for name in pacer_plugin_ops::public::OPERATIONS
        .iter()
        .chain(pacer_plugin_ops::mutations::MUTATION_OPERATIONS)
    {
        assert!(super::service_registry("").get(name).is_some(), "{name}");
        assert!(super::service_registry(name).get(name).is_none(), "{name}");
    }
    assert_eq!(
        pacer_plugin_ops::public::OPERATIONS.len()
            + pacer_plugin_ops::mutations::MUTATION_OPERATIONS.len(),
        12
    );
    assert!(registry("").get("task.log").is_some());
    assert!(registry("").get("task.prune").is_some());
    assert!(registry("").get("task.restore").is_some());
    assert!(registry("activity.list").get("activity.list").is_none());
    assert!(registry("activity.list").get("task.log").is_some());
    assert!(registry("task.prune").get("task.prune").is_none());
    assert!(registry("task.prune").get("task.restore").is_some());
    assert!(registry("").get("task.clean").is_some());
    assert!(registry("task.clean").get("task.clean").is_none());
    assert!(registry("*").names().is_empty());
    assert!(registry("").get("task.dismiss").is_some());
    assert!(registry("task.dismiss").get("task.dismiss").is_none());
    assert!(registry("").get("task.diff").is_some());
    assert!(registry("task.diff").get("task.diff").is_none());
    assert!(registry("task.list").get("task.list").is_none());
    assert!(registry("task.get").get("task.get").is_none());
    assert!(registry("task.list").get("task.get").is_some());
    assert!(registry("snapshot.get").get("snapshot.get").is_none());
    assert!(registry("snapshot.get").get("task.list").is_some());
    for op in pacer_task_ops::task_delegation_ops::DELEGATION_OPS {
        assert!(registry("").get(op).is_some());
        assert!(registry(op).get(op).is_none());
    }
    assert!(registry("").get("task.stop").is_some());
    assert!(registry("task.stop").get("task.stop").is_none());
    assert!(registry("").get("task.send").is_some());
    assert!(registry("task.send").get("task.send").is_none());
    assert!(registry("").get("task.wait").is_some());
    assert!(registry("task.wait").get("task.wait").is_none());
    assert!(registry("").get("task.review").is_some());
    assert!(registry("task.review").get("task.review").is_none());
    assert!(registry("").get("limits.refresh").is_some());
    assert!(registry("limits.refresh").get("limits.refresh").is_none());
    assert!(registry("").get("runner.check").is_some());
    assert!(registry("runner.check").get("runner.check").is_none());
    assert!(registry("").get("assistant.ask").is_some());
    assert!(registry("assistant.ask").get("assistant.ask").is_none());
    assert!(registry("").get("assistant.cancel").is_some());
    assert!(
        registry("assistant.cancel")
            .get("assistant.cancel")
            .is_none()
    );
    assert!(registry("").get("assistant.summarise").is_some());
    assert!(
        registry("assistant.summarise")
            .get("assistant.summarise")
            .is_none()
    );
    // `assistant.tool` is native for a turn this process opened; any other turn stays with the core.
    assert!(registry("").get("assistant.tool").is_some());
    let ctx = pacer_foundation::Ctx::with(
        "/nonexistent".into(),
        "/nonexistent/pacer".into(),
        Default::default(),
        1.0,
    );
    assert!(crate::native::forward::stays_forwarded(
        &ctx,
        "assistant.tool",
        &serde_json::json!({"turnId": "turn-1", "name": "budget"})
    ));
}

#[test]
fn service_install_has_effects_but_update_apply_is_fully_native() {
    for name in ["service.install", "update.apply"] {
        assert!(registry("").get(name).is_some(), "{name}");
        assert!(super::service_registry("").get(name).is_some(), "{name}");
        assert!(registry(name).get(name).is_none(), "{name}");
        assert_eq!(
            super::install_apply_sync::uses_effects(name),
            name == "service.install",
            "{name}"
        );
    }
    assert!(!super::install_apply_sync::uses_effects("service.status"));
    let ctx = |env: &[(&str, &str)]| {
        let env = env
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        pacer_foundation::Ctx::with("/nonexistent".into(), "/nonexistent".into(), env, 1.0)
    };
    let grant = ctx(&[("PACER_WORK_GRANT", "g")]);
    let params = serde_json::json!({});
    assert!(super::service_agent_stays_forwarded(
        &grant,
        "service.install",
        &params
    ));
    assert!(super::service_agent_stays_forwarded(
        &grant,
        "update.apply",
        &params
    ));
    assert!(!super::install_apply_sync::stays_forwarded(
        &grant,
        "service.status"
    ));
}

#[test]
fn agent_ops_are_native_with_a_core_effects_bridge() {
    let agent_ops = [
        "agent.preview",
        "agent.connect",
        "agent.undo",
        "agent.disconnect",
    ];
    for name in agent_ops {
        assert!(registry("").get(name).is_some(), "{name}");
        assert!(super::service_registry("").get(name).is_some(), "{name}");
        assert!(super::agent_apply_sync::uses_effects(name), "{name}");
    }
    // `agent.detect` is native (it reads and writes no plugin files), so it has no effects phase.
    assert!(!super::agent_apply_sync::uses_effects("agent.detect"));
    assert!(!super::agent_apply_sync::uses_effects("service.status"));
    let ctx = |env: &[(&str, &str)]| {
        let env = env
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        pacer_foundation::Ctx::with("/nonexistent".into(), "/nonexistent".into(), env, 1.0)
    };
    // A work-grant caller forwards to TypeScript, as the reference path does.
    let grant = ctx(&[("PACER_WORK_GRANT", "g")]);
    for name in agent_ops {
        assert!(
            super::agent_apply_sync::stays_forwarded(&grant, name),
            "{name}"
        );
        let params = serde_json::json!({"agent": "codex"});
        assert!(
            super::agent_apply_sync::admit(&grant, name, &params).is_ok(),
            "{name}"
        );
    }
    assert!(!super::agent_apply_sync::stays_forwarded(
        &ctx(&[]),
        "agent.preview"
    ));
}

#[tokio::test]
async fn install_apply_bridge_names_reach_core_endpoints() {
    // Without a Core target the bridge reports a restarting core, not an unknown bridge.
    for bridge in [
        "service.effects",
        "update.effects",
        "onboarding.effects",
        "host.effects",
    ] {
        let body = serde_json::json!({"request": {}});
        let result = crate::native::core_bridge_sync::http(None, bridge, body).await;
        assert!(
            matches!(&result, Err(error) if error.message == "pacer core is restarting"),
            "{bridge}"
        );
    }
}

#[test]
fn install_apply_bridges_wait_like_the_forwarded_path() {
    use crate::native::core_bridge_sync::deadline;
    assert_eq!(deadline("service.effects"), None);
    assert_eq!(deadline("update.effects"), None);
    assert_eq!(deadline("onboarding.effects"), None);
    assert_eq!(deadline("host.effects"), None);
    assert_eq!(
        deadline("setup.effects"),
        Some(std::time::Duration::from_secs(120))
    );
}

#[test]
fn service_handover_and_work_are_native_without_a_core_bridge() {
    // S4.10: service.handover and service.work are answered natively (no handover effects
    // bridge); work-grant callers still forward, as Core checks their scope.
    for name in ["service.handover", "service.work"] {
        assert!(registry("").get(name).is_some(), "{name}");
        assert!(super::service_registry("").get(name).is_some(), "{name}");
        assert!(registry(name).get(name).is_none(), "{name}");
    }
    let ctx = |env: &[(&str, &str)]| {
        let env = env
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        pacer_foundation::Ctx::with("/nonexistent".into(), "/nonexistent".into(), env, 1.0)
    };
    let grant = ctx(&[("PACER_WORK_GRANT", "g")]);
    let params = serde_json::json!({});
    assert!(pacer_update::handover::stays_forwarded(&grant));
    assert!(!pacer_update::handover::stays_forwarded(&ctx(&[])));
    assert!(!super::service_agent_stays_forwarded(
        &ctx(&[]),
        "service.handover",
        &params
    ));
    assert!(super::service_agent_stays_forwarded(
        &grant,
        "service.handover",
        &params
    ));
}

#[test]
#[allow(clippy::unwrap_used)]
fn onboarding_try_is_native_without_an_effects_bridge() {
    // Onboarding queues through native admission; no effects bridge remains.
    assert!(
        registry("").get("onboarding.try").is_some(),
        "onboarding.try"
    );
    assert!(
        super::service_registry("").get("onboarding.try").is_some(),
        "onboarding.try"
    );
    assert!(
        registry("onboarding.try").get("onboarding.try").is_none(),
        "onboarding.try"
    );
    let executor = pacer_foundation::Ctx::with(
        "/nonexistent".into(),
        "/nonexistent".into(),
        [("PACER_ROLE".into(), "executor".into())].into(),
        1.0,
    );
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let registry = registry("");
    let op = registry.get("onboarding.try").unwrap();
    let error = runtime
        .block_on((op.call)(&executor, serde_json::json!({})))
        .unwrap_err();
    assert_eq!(error.code, pacer_foundation::api::Code::NotAllowed);
}

#[test]
fn host_check_clean_repo_setup_and_terminal_are_registered() {
    // host.check, host.clean, host.repo.setup and host.terminal answer refusals
    // natively and run their jobs through Core's whole-operation host effects bridge;
    // the terminal opening itself stays in Core.
    for name in [
        "host.check",
        "host.clean",
        "host.repo.setup",
        "host.terminal",
    ] {
        assert!(registry("").get(name).is_some(), "{name}");
        assert!(super::service_registry("").get(name).is_some(), "{name}");
        assert!(registry(name).get(name).is_none(), "{name}");
    }
}

#[test]
fn service_registers_plugin_reads_and_mutations_with_individual_fallbacks() {
    for name in super::plugins::registered_names() {
        assert!(super::service_registry("").get(name).is_some(), "{name}");
        assert!(super::service_registry(name).get(name).is_none(), "{name}");
        assert!(registry("").get(name).is_none(), "stdio {name}");
    }
    for name in [
        "strategy.list",
        "strategy.show",
        "strategy.use",
        "strategy.save",
        "strategy.remove",
        "strategy.preview",
        "executor.setup.models",
        "executor.setup.connect",
        "executor.setup.candidates",
        "strategy.build",
        "setup.init",
        "job.list",
        "job.get",
        "job.cancel",
        "routing.get",
        "routing.set",
        "runner.set",
        "runner.reorder",
        "runner.remove",
        "runner.settings.get",
        "runner.settings.save",
        "runner.models.get",
        "runner.models.set",
        "runner.models.set_many",
        "executor.models.available",
        "notifications.get",
        "notifications.set",
        "config.get",
        "config.set",
        "host.suggest",
        "host.list",
        "host.get",
        "host.add",
        "host.set",
        "host.remove",
        "host.repo.map",
        "host.account.add",
        "delegation.pause",
        "delegation.resume",
        "mode.hold",
        "mode.release",
        "limits.report",
        "limits.check",
        "routing.status",
        "routing.route",
        "task.retry_options",
        "task.request_review",
        "task.send",
        "task.stop",
        "task.review",
        "task.dismiss",
        "task.diff",
        "task.list",
        "task.get",
        "session.context",
        "snapshot.get",
        "version.get",
        "api.list",
        "api.describe",
        "machine.get",
        "machine.set",
        "machine.rotate",
        "files.search",
        "setup.check",
        "setup.health",
        "doctor.run",
        "onboarding.skip",
        "repo.list",
        "repo.add",
        "repo.remove",
        "project.messaging.get",
        "project.messaging.set",
        "project.messaging.remove",
        "project.strategy.list",
        "project.strategy.get",
        "project.strategy.set",
        "project.strategy.remove",
        "msg.inbox",
        "msg.log",
        "msg.read",
        "msg.policy",
        "tree.status",
        "msg.send",
        "msg.wait",
        "msg.confirm",
        "msg.close",
        "dispatch.config.get",
        "dispatch.tierTargets.get",
        "dispatch.tierTargets.set",
        "dispatch.tree",
        "dispatch.list",
        "dispatch.events",
        "dispatch.submit",
        "dispatch.child",
        "dispatch.wait",
        "dispatch.review",
        "dispatch.retry",
        "dispatch.answer",
        "dispatch.stop",
        "dispatch.dependencies",
        "dispatch.dependencies.waive",
        "dispatch.analytics",
        "dispatch.learning.reset",
        "dispatch.models",
        "dispatch.refresh",
        "dispatch.enforcement.consent",
        "insights.summary",
        "discovery.set",
        "discovery.respond",
        "desktop.reconcile.status",
        "desktop.reconcile.request",
        "desktop.reconcile.cancel",
        "assistant.status",
        "assistant.settings.get",
        "assistant.settings.set",
        "assistant.candidates",
        "assistant.conversations",
        "assistant.conversation",
        "assistant.turn",
        "assistant.delete",
        "assistant.fork",
        "assistant.card.record",
        "assistant.card.refresh",
    ] {
        assert!(super::service_registry("").get(name).is_some(), "{name}");
        assert!(super::service_registry(name).get(name).is_none(), "{name}");
    }
    assert!(super::service_registry("").get("config.get").is_some());
    assert!(
        super::service_registry("config.get")
            .get("config.get")
            .is_none()
    );
    // P4d-4: retired install is native HTTP refuse; stdio stays TypeScript.
    assert!(super::service_registry("").get("plugin.install").is_some());
    assert!(
        super::service_registry("plugin.install")
            .get("plugin.install")
            .is_none()
    );
    assert!(registry("").get("plugin.install").is_none());
    assert!(super::service_registry("*").names().is_empty());
    assert!(registry("").get("plugin.list").is_none());
}

#[test]
fn the_eight_retired_operations_are_native_refusals_and_never_forward() {
    let ctx = pacer_foundation::Ctx::with(
        "/nonexistent".into(),
        "/nonexistent".into(),
        Default::default(),
        1.0,
    );
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap_or_else(|error| unreachable!("{error}"));
    for name in pacer_install::retired::RETIRED {
        let op = registry("")
            .get(name)
            .map(|op| op.call)
            .unwrap_or_else(|| unreachable!("{name} is registered"));
        let message = match runtime.block_on(op(&ctx, serde_json::json!({}))) {
            Ok(value) => unreachable!("{name} answered {value}"),
            Err(error) => error.message,
        };
        assert_eq!(message, format!("retired in this version: {name}"));
        assert!(!super::forward::desktop::stays_forwarded(
            &ctx,
            name,
            &serde_json::json!({})
        ));
    }
}
