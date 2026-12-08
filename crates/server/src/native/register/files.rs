use pacer_foundation::api::NativeOp;
use pacer_task_ops::files_search_ops;

pub(crate) fn ops() -> &'static [NativeOp] {
    &[NativeOp {
        name: "files.search",
        call: files_search_ops::files_search_op,
    }]
}
