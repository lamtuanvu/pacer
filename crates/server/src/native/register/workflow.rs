use pacer_foundation::api::NativeOp;

pub(crate) fn ops() -> &'static [NativeOp] {
    pacer_workflow::ops()
}
