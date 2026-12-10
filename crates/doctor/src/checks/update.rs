//! The update check, from what the last `update.check` cached: never the network. Whether a
//! newer release exists is information, not a fault; the person runs `pacer update`.
use crate::{env::DoctorEnv, model::Check, registry::DoctorCheck};
use serde_json::Value;

pub struct UpdateCheck;

const NAME: &str = "Update";

impl DoctorCheck for UpdateCheck {
    fn id(&self) -> &'static str {
        NAME
    }

    fn run(&self, env: &DoctorEnv) -> Vec<Check> {
        let Some(cache) = std::fs::read(env.ctx.pacer_home.join("update-check.json"))
            .ok()
            .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
        else {
            return vec![];
        };
        let Some(current) = cache["current"].as_str() else {
            return vec![];
        };
        if let Some(error) = cache["error"].as_str() {
            return vec![Check::info(
                NAME,
                format!("The last update check failed: {error}"),
            )];
        }
        let ago = cache["checkedAt"].as_f64().map_or(String::new(), |at| {
            format!(
                " (checked {} h ago)",
                ((env.ctx.now - at).max(0.0) / 3600.0).floor()
            )
        });
        vec![match cache["latest"].as_str() {
            Some(latest) if latest != current => Check::info(
                NAME,
                format!("pacer {latest} is available; this is {current}{ago}"),
            )
            .fix("pacer update"),
            _ => Check::ok(
                NAME,
                format!("pacer {current} is the latest known release{ago}"),
            ),
        }]
    }
}
