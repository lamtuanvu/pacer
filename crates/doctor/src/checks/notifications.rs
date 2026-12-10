//! Notification health: the level, the registered desktop's permission and the last test.
use crate::{
    env::DoctorEnv,
    model::{Check, Evidence, remedies},
    registry::DoctorCheck,
};
use serde_json::Value;

pub struct Notifications;

const NAME: &str = "Notifications";
const LAPSE_S: f64 = 45.0;

fn read(path: &std::path::Path) -> Option<Value> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

fn valid_level(settings: Option<Value>) -> Option<String> {
    settings
        .and_then(|s| s["notifications"].as_str().map(str::to_owned))
        .filter(|l| matches!(l.as_str(), "off" | "important" | "all"))
}

/// The legacy plugin-data directory (`pluginDataDir`): `settings.json` there held the level
/// before it moved into the pacer home.
fn legacy_dir(ctx: &pacer_foundation::Ctx) -> std::path::PathBuf {
    let base = ctx
        .env
        .get("PACER_ORCA_USER_DATA")
        .filter(|v| !v.is_empty())
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| {
            if cfg!(target_os = "macos") {
                ctx.home.join("Library/Application Support/orca")
            } else {
                ctx.env
                    .get("XDG_CONFIG_HOME")
                    .map(std::path::PathBuf::from)
                    .unwrap_or_else(|| ctx.home.join(".config"))
                    .join("orca")
            }
        });
    base.join("plugins-data/lamtuanvu.pacer")
}

/// Read-only `getLevel`: the pacer home's own level, then the legacy plugin-data file's, else
/// `important`. TypeScript wrote the legacy value back; doctor never writes.
fn level(ctx: &pacer_foundation::Ctx) -> String {
    valid_level(read(&ctx.pacer_home.join("settings.json")))
        .or_else(|| valid_level(read(&legacy_dir(ctx).join("settings.json"))))
        .unwrap_or_else(|| "important".into())
}

fn num(value: &Value) -> Option<f64> {
    value.as_f64()
}

impl DoctorCheck for Notifications {
    fn id(&self) -> &'static str {
        NAME
    }

    fn run(&self, env: &DoctorEnv) -> Vec<Check> {
        let (home, now) = (&env.ctx.pacer_home, env.ctx.now);
        if level(&env.ctx) == "off" {
            return vec![Check::info(NAME, "Notifications are off")];
        }
        let rows = read(&home.join("state/clients.json"));
        let live: Vec<&Value> = rows
            .as_ref()
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter(|c| num(&c["heartbeatAt"]).is_some_and(|h| now - h <= LAPSE_S))
            .collect();
        // The OS presenter is the latest live desktop notifier; failing that, the latest desktop.
        let desktop = live
            .iter()
            .rev()
            .find(|c| c["kind"] == "desktop" && c["notifier"] == true)
            .or_else(|| live.iter().rev().find(|c| c["kind"] == "desktop"));
        let Some(desktop) = desktop else {
            return vec![
                Check::info(
                    NAME,
                    "The pacer app isn't open; banners come from the system fallback",
                )
                .evidence(Evidence::Unverified),
            ];
        };
        let health = read(&home.join("state/notification-health.json")).unwrap_or(Value::Null);
        match desktop["notification_permission"].as_str() {
            Some("unsupported") => {
                return vec![Check::info(
                    NAME,
                    "This development build can't post banners",
                )];
            }
            None => {
                let fresh = num(&desktop["registeredAt"]).is_some_and(|r| now - r < 10.0);
                return vec![Check::info(
                    NAME,
                    if fresh {
                        "Checking notification permission…"
                    } else {
                        "Update the pacer app to check notifications"
                    },
                )];
            }
            Some("not_determined") => {
                return vec![
                    Check::warn(NAME, "Notification permission not asked yet")
                        .remedy(remedies::allow_notifications()),
                ];
            }
            Some("denied") => {
                return vec![
                    Check::warn(NAME, "Notifications are blocked in System Settings").remedy(
                        remedies::notification_settings("Turn on Allow notifications for pacer"),
                    ),
                ];
            }
            Some("provisional") => {
                return vec![
                    Check::warn(NAME, "Notifications arrive quietly, without banners")
                        .remedy(remedies::notification_settings("Choose Banners for pacer")),
                ];
            }
            Some(_) => {}
        }
        if desktop["notification_alerts"] == "none" {
            return vec![
                Check::warn(NAME, "Notifications arrive quietly, without banners")
                    .remedy(remedies::notification_settings("Choose Banners for pacer")),
            ];
        }
        let (sent, acked) = (num(&health["sent_at"]), num(&health["acked_at"]));
        let last_ok = num(&health["last_ok_at"]);
        let error_at = num(&health["last_error"]["at"]);
        let error_newer = error_at.is_some_and(|e| last_ok.is_none_or(|o| e > o));
        let unacked = health["key"].is_string()
            && sent.is_some_and(|s| acked.is_none_or(|a| a < s) && now - s > 15.0);
        if error_newer || unacked {
            let detail = if error_newer {
                format!(
                    "The banner was rejected: {}",
                    health["last_error"]["message"].as_str().unwrap_or("")
                )
            } else {
                "The desktop didn't confirm the test notification".to_owned()
            };
            return vec![Check::warn(NAME, detail).remedy(remedies::test_notification())];
        }
        let changed = num(&desktop["permission_changed_at"]);
        let tested = desktop["notification_permission"] == "authorized"
            && health["delivered"] == true
            && matches!((sent, acked), (Some(s), Some(a)) if a >= s && changed.is_none_or(|c| a >= c));
        if tested {
            let mut check =
                Check::ok(NAME, "Banners allowed · test delivered").evidence(Evidence::Tested);
            check.tested_at = acked;
            return vec![check];
        }
        vec![Check::ok(NAME, "Banners allowed · not tested yet").evidence(Evidence::Configured)]
    }
}
