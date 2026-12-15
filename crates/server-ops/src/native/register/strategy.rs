use pacer_config_ops::{config_writes, strategy_preview_ops};
use pacer_foundation::api::NativeOp;

pub(crate) fn ops() -> &'static [NativeOp] {
    &[
        NativeOp {
            name: "strategy.list",
            call: config_writes::strategy_list,
        },
        NativeOp {
            name: "strategy.show",
            call: config_writes::strategy_show,
        },
        NativeOp {
            name: "strategy.use",
            call: config_writes::strategy_use,
        },
        NativeOp {
            name: "strategy.save",
            call: config_writes::strategy_save,
        },
        NativeOp {
            name: "strategy.remove",
            call: config_writes::strategy_remove,
        },
        NativeOp {
            name: "strategy.preview",
            call: strategy_preview_ops::strategy_preview_stub,
        },
    ]
}
