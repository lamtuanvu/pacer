//! Frozen `limits.refresh` parity goldens. `test/native-agent-limits-parity.test.ts`
//! records the rows from the TypeScript reference with `UPDATE_M3_GOLDENS=1`;
//! this replays the same cases through the Rust op. B12's own `refresh_account_usage`
//! parity is in `crates/status/tests/usage.rs`.
#![allow(clippy::unwrap_used)]
use pacer_config_ops::limits_refresh_ops::limits_refresh_with;
use pacer_foundation::Ctx;
use pacer_status::usage::{ReadMode, UsageFuture, UsageReads};
use serde_json::{Value, json};
use std::collections::HashMap;

struct GoldUsage {
    rows: HashMap<String, Value>,
}

impl UsageReads for GoldUsage {
    fn read_account_usage<'a>(
        &'a self,
        _ctx: &'a Ctx,
        _account: &'a Value,
        _runners: &'a [Value],
        _hosts: &'a Value,
        _mode: ReadMode,
    ) -> UsageFuture<'a> {
        Box::pin(async { Ok(json!({"windows": [], "capturedAt": null, "stale": true})) })
    }

    fn refresh_account_usage<'a>(
        &'a self,
        _ctx: &'a Ctx,
        name: &'a str,
        _automatic: bool,
    ) -> UsageFuture<'a> {
        let row = self.rows.get(name).cloned().unwrap_or_else(|| {
            json!({"account": name, "capability": "unavailable", "outcome": "unsupported",
                "capturedAt": null, "source": null, "error": null})
        });
        Box::pin(async move { Ok(row) })
    }
}

#[test]
fn limits_refresh_matches_typescript_goldens() {
    let golden: Value =
        serde_json::from_str(include_str!("../../../test/fixtures/m3/agent/limits-refresh.json"))
            .unwrap();
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("strategy.yaml"),
        golden["strategy"].as_str().unwrap(),
    )
    .unwrap();
    let ctx = Ctx::with(dir.path().into(), dir.path().into(), HashMap::new(), 1_700_000_000.5);
    let usage = GoldUsage {
        rows: golden["usageReplies"]
            .as_object()
            .unwrap()
            .iter()
            .map(|(name, row)| (name.clone(), row.clone()))
            .collect(),
    };
    let runtime = tokio::runtime::Builder::new_current_thread().build().unwrap();
    for (step, expected) in golden["steps"]
        .as_array()
        .unwrap()
        .iter()
        .zip(golden["expected"].as_array().unwrap())
    {
        let actual = runtime
            .block_on(limits_refresh_with(&ctx, &step["params"], &usage))
            .unwrap();
        assert_eq!(&json!({"result": actual}), expected, "{}", step["op"]);
    }
}
