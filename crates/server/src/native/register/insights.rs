use pacer_dispatch_ops::insights_ops;
use pacer_foundation::api::NativeOp;

pub(crate) fn ops() -> &'static [NativeOp] {
    &[NativeOp {
        name: "insights.summary",
        call: insights_ops::insights_summary,
    }]
}
