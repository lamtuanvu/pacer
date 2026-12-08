use pacer_config_ops::{host_check_clean_setup_ops, host_mut_ops, host_read_ops};
use pacer_foundation::api::NativeOp;

pub(crate) fn ops() -> &'static [NativeOp] {
    &[
        NativeOp {
            name: "host.suggest",
            call: host_read_ops::host_suggest,
        },
        NativeOp {
            name: "host.list",
            call: host_read_ops::host_list_stub,
        },
        NativeOp {
            name: "host.get",
            call: host_read_ops::host_get_stub,
        },
        NativeOp {
            name: "host.add",
            call: host_mut_ops::host_add,
        },
        NativeOp {
            name: "host.set",
            call: host_mut_ops::host_set_stub,
        },
        NativeOp {
            name: "host.remove",
            call: host_mut_ops::host_remove,
        },
        NativeOp {
            name: "host.repo.map",
            call: host_mut_ops::host_repo_map,
        },
        NativeOp {
            name: "host.account.add",
            call: host_mut_ops::host_account_add,
        },
        NativeOp {
            name: "host.check",
            call: host_check_clean_setup_ops::host_effects_stub,
        },
        NativeOp {
            name: "host.clean",
            call: host_check_clean_setup_ops::host_effects_stub,
        },
        NativeOp {
            name: "host.repo.setup",
            call: host_check_clean_setup_ops::host_effects_stub,
        },
        NativeOp {
            name: "host.terminal",
            call: host_check_clean_setup_ops::host_effects_stub,
        },
    ]
}
