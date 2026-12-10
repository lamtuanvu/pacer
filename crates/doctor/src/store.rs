//! The doctor report store: `diagnostics/doctor-latest.json`, compact JSON, mode 0600. A run
//! writes nothing else.
use crate::model::Check;
use pacer_foundation::{Ctx, fsutil::write_private};
use serde_json::{Map, Value, json};
use std::path::PathBuf;

pub fn report_path(ctx: &Ctx) -> PathBuf {
    ctx.pacer_home.join("diagnostics/doctor-latest.json")
}

/// A number as `JSON.stringify` writes it: whole values have no fraction.
fn js_number(value: f64) -> Value {
    if value.fract() == 0.0 && value.abs() < 9_007_199_254_740_992.0 {
        json!(value as i64)
    } else {
        json!(value)
    }
}

/// `{checkedAt, checks, planner?, repairAvailable?}`, the shape `setup.health` and the app read.
pub fn build_report(
    ctx: &Ctx,
    checks: &[Check],
    target: Option<(String, bool)>,
) -> Result<Value, String> {
    let mut report = Map::new();
    report.insert("checkedAt".into(), js_number(ctx.now));
    report.insert(
        "checks".into(),
        serde_json::to_value(checks).map_err(|e| e.to_string())?,
    );
    if let Some((planner, repair)) = target {
        report.insert("planner".into(), planner.into());
        report.insert("repairAvailable".into(), repair.into());
    }
    Ok(Value::Object(report))
}

pub fn store(ctx: &Ctx, report: &Value) -> Result<(), String> {
    write_private(
        &report_path(ctx),
        pacer_js_json::stringify(report).as_bytes(),
    )
    .map_err(|e| e.to_string())
}
