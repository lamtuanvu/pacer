use pacer_account_ops::{
    account_add, account_adopt, account_edit, account_models, account_remove, account_test,
};
use pacer_foundation::api::NativeOp;

pub(crate) fn ops() -> &'static [NativeOp] {
    &[
        NativeOp {
            name: "account.add",
            call: account_add,
        },
        NativeOp {
            name: "account.set",
            call: pacer_account_ops::account_set,
        },
        NativeOp {
            name: "account.edit",
            call: account_edit,
        },
        NativeOp {
            name: "account.adopt",
            call: account_adopt,
        },
        NativeOp {
            name: "account.remove",
            call: account_remove,
        },
        NativeOp {
            name: "account.models",
            call: account_models,
        },
        NativeOp {
            name: "account.test",
            call: account_test,
        },
        NativeOp {
            name: "account.usage.check",
            call: crate::native::usage_jobs::account_usage_check,
        },
        NativeOp {
            name: "account.list",
            call: crate::native::local_lists::account_list,
        },
        NativeOp {
            name: "account.signin",
            call: crate::native::signin_jobs::account_signin,
        },
    ]
}
