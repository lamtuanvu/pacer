use pacer_discovery_ops::{discovery_ops, network_ops};
use pacer_foundation::api::NativeOp;
use pacer_machine_ops::machine_identity;

pub(crate) fn ops() -> &'static [NativeOp] {
    &[
        NativeOp {
            name: "discovery.set",
            call: discovery_ops::discovery_set,
        },
        NativeOp {
            name: "discovery.respond",
            call: discovery_ops::discovery_respond,
        },
        NativeOp {
            name: "discovery.list",
            call: discovery_list,
        },
        NativeOp {
            name: "discovery.network.get",
            call: discovery_network_get,
        },
        NativeOp {
            name: "discovery.network.set",
            call: discovery_network_set,
        },
    ]
}

/// `network.name` is the advertised machine name from the machine identity.
#[allow(clippy::result_large_err)] // CoreError is the shared public operation ABI.
fn discovery_list(
    ctx: &pacer_foundation::Ctx,
    params: serde_json::Value,
) -> pacer_foundation::api::OpFuture<'_> {
    Box::pin(network_ops::discovery_list(ctx, params, move || {
        let machine = machine_identity::machine_get(ctx, &machine_identity::Env::system())?;
        Ok(machine["name"].clone())
    }))
}

fn discovery_network_get(
    ctx: &pacer_foundation::Ctx,
    params: serde_json::Value,
) -> pacer_foundation::api::OpFuture<'_> {
    Box::pin(network_ops::discovery_network_get(ctx, params))
}

fn discovery_network_set(
    ctx: &pacer_foundation::Ctx,
    params: serde_json::Value,
) -> pacer_foundation::api::OpFuture<'_> {
    Box::pin(network_ops::discovery_network_set(ctx, params))
}
