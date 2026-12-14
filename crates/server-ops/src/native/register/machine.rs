use pacer_foundation::api::NativeOp;
use pacer_machine_ops::machine_ops;

pub fn ops() -> &'static [NativeOp] {
    &[
        NativeOp {
            name: "machine.get",
            call: machine_ops::machine_get,
        },
        NativeOp {
            name: "machine.set",
            call: machine_ops::machine_set,
        },
        NativeOp {
            name: "machine.rotate",
            call: machine_ops::machine_rotate,
        },
    ]
}
