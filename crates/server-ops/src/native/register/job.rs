use pacer_config_ops::{executor_setup_ops, setup_effects};
use pacer_foundation::api::NativeOp;
use pacer_task_ops::job_ops;

pub(crate) fn ops() -> &'static [NativeOp] {
    &[
        NativeOp {
            name: "executor.setup.models",
            call: executor_setup_ops::executor_setup_models,
        },
        NativeOp {
            name: "executor.setup.connect",
            call: executor_setup_ops::executor_setup_connect,
        },
        NativeOp {
            name: "executor.setup.candidates",
            call: setup_effects::effects_stub,
        },
        NativeOp {
            name: "strategy.build",
            call: setup_effects::effects_stub,
        },
        NativeOp {
            name: "setup.init",
            call: setup_effects::effects_stub,
        },
        NativeOp {
            name: "job.list",
            call: job_ops::job_list,
        },
        NativeOp {
            name: "job.get",
            call: job_ops::job_get,
        },
        NativeOp {
            name: "job.cancel",
            call: job_ops::job_cancel,
        },
    ]
}
