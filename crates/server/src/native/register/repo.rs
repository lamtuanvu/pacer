use pacer_config_ops::{project_messaging_ops, project_strategy_ops, repo_ops, repo_registry_ops};
use pacer_foundation::api::NativeOp;

pub(crate) fn ops() -> &'static [NativeOp] {
    &[
        NativeOp {
            name: "repo.list",
            call: repo_registry_ops::repo_list,
        },
        NativeOp {
            name: "repo.add",
            call: repo_registry_ops::repo_add,
        },
        NativeOp {
            name: "repo.remove",
            call: repo_ops::repo_remove,
        },
        NativeOp {
            name: "issue.import",
            call: pacer_issues::issue_import,
        },
        NativeOp {
            name: "issue.search",
            call: pacer_issues::issue_search,
        },
        NativeOp {
            name: "project.messaging.get",
            call: project_messaging_ops::project_messaging_get,
        },
        NativeOp {
            name: "project.messaging.set",
            call: project_messaging_ops::project_messaging_set,
        },
        NativeOp {
            name: "project.messaging.remove",
            call: project_messaging_ops::project_messaging_remove,
        },
        NativeOp {
            name: "project.strategy.list",
            call: project_strategy_ops::project_strategy_list,
        },
        NativeOp {
            name: "project.strategy.get",
            call: project_strategy_ops::project_strategy_get,
        },
        NativeOp {
            name: "project.strategy.set",
            call: project_strategy_ops::project_strategy_set,
        },
        NativeOp {
            name: "project.strategy.remove",
            call: project_strategy_ops::project_strategy_remove,
        },
    ]
}
