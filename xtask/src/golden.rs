//! Recorder dispatch for committed golden files. Goldens are recorded by Bun
//! scripts from the TypeScript implementation and replayed by Rust tests.

use std::{error::Error, path::Path, process::Command};

/// The supported areas and their recorder scripts (workspace-relative).
pub fn script(area: &str) -> Option<&'static str> {
    match area {
        "cli" => Some("scripts/golden/cli.ts"),
        "status-line" => Some("scripts/golden/status-line.ts"),
        "dashboard-frame" => Some("test/fixtures/dashboard-frame/generate.ts"),
        _ => None,
    }
}

/// Run one recorder. `--check` writes to a temporary directory and diffs, so
/// it only works for recorders that implement it (the CLI recorder).
pub fn run(root: &Path, area: &str, check: bool) -> Result<(), Box<dyn Error>> {
    let script = script(area).ok_or_else(|| {
        "usage: cargo xtask golden <cli|status-line|dashboard-frame> [--check]".to_string()
    })?;
    let mut command = Command::new("bun");
    command
        .current_dir(root)
        .arg(script)
        .env("TZ", "Asia/Ho_Chi_Minh");
    if check && area == "cli" {
        command.arg("--check");
    }
    let status = command.status()?;
    if !status.success() {
        return Err(format!("golden recorder {area} failed: {status}").into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_known_areas_and_rejects_unknown_ones() {
        assert_eq!(script("cli"), Some("scripts/golden/cli.ts"));
        assert_eq!(script("status-line"), Some("scripts/golden/status-line.ts"));
        assert_eq!(
            script("dashboard-frame"),
            Some("test/fixtures/dashboard-frame/generate.ts")
        );
        assert_eq!(script("x"), None);
    }
}
