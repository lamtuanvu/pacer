//! The activity profile the pacer learned, or the calendar pace it falls back to.
use crate::{env::DoctorEnv, model::Check, registry::DoctorCheck};
use serde_json::Value;

pub struct Activity;

/// `isCalendar` (`src/pace/clock.ts`): fewer than seven days, or no active hour.
fn usable(profile: &Value) -> Option<u64> {
    let bins = profile["bins"].as_array()?;
    let active = profile["active"].as_array()?;
    let days = profile["days"].as_u64()?;
    (bins.len() == 168 && days >= 7 && active.iter().any(|a| a == &Value::Bool(true)))
        .then_some(days)
}

impl DoctorCheck for Activity {
    fn id(&self) -> &'static str {
        "Activity"
    }

    fn run(&self, env: &DoctorEnv) -> Vec<Check> {
        let profile: Option<Value> = std::fs::read(env.ctx.pacer_home.join("activity.json"))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok());
        let detail = match profile.as_ref().and_then(usable) {
            Some(days) => format!("learned from {days} days"),
            None => "calendar pace".to_owned(),
        };
        vec![Check::info("Activity", detail)]
    }
}
