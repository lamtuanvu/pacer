use pacer_foundation::api::NativeOp;
use pacer_machine_ops::client_ops;

pub(crate) fn ops() -> &'static [NativeOp] {
    &[
        NativeOp {
            name: "client.register",
            call: client_ops::client_register,
        },
        NativeOp {
            name: "client.heartbeat",
            call: client_ops::client_heartbeat,
        },
        NativeOp {
            name: "client.list",
            call: client_ops::client_list,
        },
        NativeOp {
            name: "client.control.enroll",
            call: client_ops::control_enroll,
        },
        NativeOp {
            name: "client.control.targets",
            call: client_ops::control_targets,
        },
        NativeOp {
            name: "client.control.request",
            call: client_ops::control_request,
        },
        NativeOp {
            name: "client.control.result",
            call: client_ops::control_result,
        },
        NativeOp {
            name: "client.control.claim",
            call: client_ops::control_claim,
        },
        NativeOp {
            name: "client.control.complete",
            call: client_ops::control_complete,
        },
        NativeOp {
            name: "notifications.test",
            call: pacer_machine_ops::notification_ops::notifications_test,
        },
        NativeOp {
            name: "notifications.ack",
            call: pacer_machine_ops::notification_ops::notifications_ack,
        },
        NativeOp {
            name: "notifications.request",
            call: pacer_machine_ops::notification_ops::notifications_request,
        },
        NativeOp {
            name: "notifications.health",
            call: pacer_doctor::ops::notifications_health,
        },
    ]
}
