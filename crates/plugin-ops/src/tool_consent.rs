//! The plugins whose tools planner sessions may use. TypeScript (`src/plugins/tool-consent.ts`) records
//! the person's choice; removing a plugin here must forget it, whether or not Core is running.
use pacer_foundation::{Ctx, api::CoreError};
use serde_json::{Value, json};

#[allow(clippy::result_large_err)] // Matches the operation boundary CoreError ABI.
pub(crate) fn forget(ctx: &Ctx, id: &str) -> Result<(), CoreError> {
    crate::private::locked(ctx, "plugin-tools", |ctx| {
        let path = ctx.pacer_home.join("plugin-tools.json");
        let bytes = match std::fs::read(&path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(crate::private::internal(e)),
        };
        // A file nobody can read allows no plugin, so there is nothing to forget in it.
        let stored: Value = serde_json::from_slice(&bytes).unwrap_or_default();
        let mut ids: Vec<&str> = stored["planner"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        if !ids.contains(&id) {
            return Ok(());
        }
        ids.retain(|other| *other != id);
        ids.sort_unstable();
        let text = format!("{}\n", json!({"v": 1, "planner": ids}));
        crate::private::write_shared(&path, text.as_bytes())
    })
}
