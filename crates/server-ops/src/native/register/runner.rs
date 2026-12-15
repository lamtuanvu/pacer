use pacer_config_ops::{available_ops, config_writes, runner_models_ops, runner_ops};
use pacer_foundation::api::NativeOp;

pub(crate) fn ops() -> &'static [NativeOp] {
    &[
        NativeOp {
            name: "runner.set",
            call: config_writes::runner_set,
        },
        NativeOp {
            name: "runner.reorder",
            call: config_writes::runner_reorder,
        },
        NativeOp {
            name: "runner.remove",
            call: config_writes::runner_remove,
        },
        NativeOp {
            name: "runner.add",
            call: crate::native::runner_jobs::runner_add,
        },
        NativeOp {
            name: "runner.check",
            call: crate::native::runner_jobs::runner_check,
        },
        NativeOp {
            name: "runner.block",
            call: runner_ops::runner_block,
        },
        NativeOp {
            name: "runner.unblock",
            call: runner_ops::runner_unblock,
        },
        NativeOp {
            name: "runner.list",
            call: crate::native::local_lists::runner_list,
        },
        NativeOp {
            name: "runner.settings.get",
            call: config_writes::runner_settings_get,
        },
        NativeOp {
            name: "runner.settings.save",
            call: config_writes::runner_settings_save,
        },
        NativeOp {
            name: "runner.models.get",
            call: runner_models_ops::runner_models_get,
        },
        NativeOp {
            name: "runner.models.set",
            call: runner_models_ops::runner_models_set,
        },
        NativeOp {
            name: "runner.models.set_many",
            call: runner_models_ops::runner_models_set_many,
        },
        NativeOp {
            name: "executor.models.available",
            call: available_ops::executor_models_available,
        },
    ]
}
