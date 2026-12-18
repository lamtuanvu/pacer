use pacer_config_ops::config_writes;
use pacer_foundation::api::NativeOp;

pub(crate) fn ops() -> &'static [NativeOp] {
    &[
        NativeOp {
            name: "routing.get",
            call: config_writes::routing_get,
        },
        NativeOp {
            name: "routing.set",
            call: config_writes::routing_set,
        },
        NativeOp {
            name: "notifications.get",
            call: config_writes::notifications_get,
        },
        NativeOp {
            name: "notifications.set",
            call: config_writes::notifications_set,
        },
        NativeOp {
            name: "config.get",
            call: pacer_config_ops::config_get_ops::config_get_native,
        },
        NativeOp {
            name: "config.set",
            call: crate::native::planner_effects::config_set,
        },
    ]
}
