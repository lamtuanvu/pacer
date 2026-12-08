use pacer_foundation::api::NativeOp;

pub(crate) fn ops() -> &'static [NativeOp] {
    &[
        NativeOp {
            name: "version.get",
            call: crate::native::meta_ops::version_get,
        },
        NativeOp {
            name: "api.list",
            call: crate::native::meta_ops::api_list,
        },
        NativeOp {
            name: "api.describe",
            call: crate::native::meta_ops::api_describe,
        },
    ]
}
