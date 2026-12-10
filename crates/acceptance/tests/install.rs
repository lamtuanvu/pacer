//! S4.0 scenario 4: the eight retired operations answer the fixed refusal, with the core off.
use pacer_acceptance::{Opts, Sandbox};
use serde_json::json;

const RETIRED: [&str; 8] = [
    "desktop.reconcile.status",
    "desktop.reconcile.request",
    "desktop.reconcile.cancel",
    "apps.list",
    "apps.add",
    "apps.update",
    "apps.open",
    "apps.remove",
];

#[test]
fn s4_0_each_retired_operation_answers_not_allowed_with_the_fixed_message() {
    let sb = Sandbox::new(Opts::core_off());
    let service = sb.serve();
    for op in RETIRED {
        let reply = sb.http(&service, op, json!({}));
        assert_eq!(reply.status, 403, "{op}: {}", reply.body);
        let error = reply.json()["error"].clone();
        assert_eq!(error["code"], "not_allowed", "{op}: {error}");
        assert_eq!(
            error["message"],
            format!("retired in this version: {op}"),
            "{op}"
        );
    }
}
