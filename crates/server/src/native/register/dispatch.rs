use pacer_dispatch_ops::{
    dependency_writes, dispatch_ops, enforcement_ops, learning_ops, lifecycle_ops, planning_ops,
    preview_ops, tier_targets_ops,
};
use pacer_foundation::api::NativeOp;

pub(crate) fn ops() -> &'static [NativeOp] {
    &[
        NativeOp {
            name: "dispatch.config.get",
            call: dispatch_ops::dispatch_config_get,
        },
        NativeOp {
            name: "dispatch.tierTargets.get",
            call: tier_targets_ops::dispatch_tier_targets_get,
        },
        NativeOp {
            name: "dispatch.tierTargets.set",
            call: tier_targets_ops::dispatch_tier_targets_set,
        },
        NativeOp {
            name: "dispatch.tree",
            call: dispatch_ops::dispatch_tree,
        },
        NativeOp {
            name: "dispatch.list",
            call: dispatch_ops::dispatch_list,
        },
        NativeOp {
            name: "dispatch.events",
            call: dispatch_ops::dispatch_events,
        },
        NativeOp {
            name: "dispatch.submit",
            call: lifecycle_ops::dispatch_submit,
        },
        NativeOp {
            name: "dispatch.child",
            call: lifecycle_ops::dispatch_child,
        },
        NativeOp {
            name: "dispatch.wait",
            call: lifecycle_ops::dispatch_wait,
        },
        NativeOp {
            name: "dispatch.review",
            call: lifecycle_ops::dispatch_review,
        },
        NativeOp {
            name: "dispatch.retry",
            call: lifecycle_ops::dispatch_retry,
        },
        NativeOp {
            name: "dispatch.answer",
            call: lifecycle_ops::dispatch_answer,
        },
        NativeOp {
            name: "dispatch.stop",
            call: lifecycle_ops::dispatch_stop,
        },
        NativeOp {
            name: "dispatch.dependencies",
            call: dependency_writes::dispatch_dependencies,
        },
        NativeOp {
            name: "dispatch.dependencies.waive",
            call: dependency_writes::dispatch_dependencies_waive,
        },
        NativeOp {
            name: "dispatch.analytics",
            call: learning_ops::dispatch_analytics,
        },
        NativeOp {
            name: "dispatch.learning.reset",
            call: learning_ops::dispatch_learning_reset,
        },
        NativeOp {
            name: "dispatch.models",
            call: planning_ops::dispatch_models,
        },
        NativeOp {
            name: "dispatch.refresh",
            call: crate::native::usage_jobs::dispatch_refresh,
        },
        NativeOp {
            name: "dispatch.enforcement.consent",
            call: planning_ops::dispatch_enforcement_consent,
        },
        NativeOp {
            name: "dispatch.enforcement",
            call: enforcement_ops::enforcement_stub,
        },
        NativeOp {
            name: "dispatch.enforcement.probe",
            call: enforcement_ops::dispatch_enforcement_probe,
        },
        NativeOp {
            name: "dispatch.enforcement.denied",
            call: enforcement_ops::enforcement_stub,
        },
        NativeOp {
            name: "dispatch.preview",
            call: preview_ops::preview_stub,
        },
        NativeOp {
            name: "dispatch.explain",
            call: preview_ops::preview_stub,
        },
    ]
}
