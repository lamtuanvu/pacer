use pacer_foundation::api::NativeOp;

pub(crate) fn ops() -> &'static [NativeOp] {
    static ALL: std::sync::OnceLock<Vec<NativeOp>> = std::sync::OnceLock::new();
    ALL.get_or_init(|| {
        pacer_workflow_run::ops::DEFINITION_OPS
            .iter()
            .chain(pacer_workflow_run::ops::OPS.iter())
            .map(|op| NativeOp {
                name: op.name,
                call: op.call,
            })
            .collect()
    })
}
