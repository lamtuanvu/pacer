//! The service follows the app (ADR 0034).
//!
//! When this app owns the installation, the bundled CLI's `service install` is the one
//! action that registers, loads and restarts the service on this app's version. Nothing
//! an old updater left behind is consulted first; this module deletes those leftovers.
use std::path::{Path, PathBuf};

/// Labels of the old updater's recovery jobs. Production labels carry a transaction id.
/// Takeover recovery jobs (`com.pacer.takeover-recovery.`) are not leftovers: service
/// takeover is a live flow.
pub const RECOVERY_PREFIXES: [&str; 1] = ["com.pacer.update."];

/// The recorded owner (ADR 0021) is the desktop app and names this bundle's CLI.
pub fn owns(pacer_home: &Path, bundled_cli: &Path) -> bool {
    let Some(record) = crate::owner::read_owner(pacer_home) else {
        return false;
    };
    let same = |a: &Path, b: &Path| match (a.canonicalize(), b.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => a == b,
    };
    record.owner == "desktop" && same(Path::new(&record.executable), bundled_cli)
}

/// Recovery job labels in `launchctl list` output (`PID<TAB>Status<TAB>Label` rows).
pub fn recovery_labels(listing: &str, prefixes: &[&str]) -> Vec<String> {
    listing
        .lines()
        .filter_map(|line| line.split('\t').nth(2))
        .map(str::trim)
        .filter(|label| {
            prefixes.iter().any(|prefix| label.starts_with(prefix))
                && label.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
        })
        .map(str::to_owned)
        .collect()
}

/// An old updater's per-installation folder or record: a 64-digit hex installation id.
fn installation_entry(name: &str) -> bool {
    let id = name.strip_suffix(".json").unwrap_or(name);
    id.len() == 64 && id.bytes().all(|b| b.is_ascii_hexdigit())
}

/// What to delete under `PACER_HOME/desktop-updates`: the transaction folders and update
/// records of the old updater. The admission database and takeover journals stay.
pub fn leftover_paths(pacer_home: &Path) -> Vec<PathBuf> {
    let updates = pacer_home.join("desktop-updates");
    let entries = |dir: &Path| -> Vec<PathBuf> {
        std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|entry| entry.file_name().to_str().is_some_and(installation_entry))
            .map(|entry| entry.path())
            .collect()
    };
    let mut paths = entries(&updates.join("native"));
    paths.extend(entries(&updates).into_iter().filter(|path| path.extension().is_some_and(|e| e == "json")));
    paths.sort();
    paths
}

/// Recovery job files the old updater published under `~/Library/LaunchAgents`.
pub fn recovery_plists(launch_agents: &Path, prefixes: &[&str]) -> Vec<PathBuf> {
    let mut paths: Vec<PathBuf> = std::fs::read_dir(launch_agents)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| {
            entry.file_name().to_str().is_some_and(|name| {
                name.ends_with(".plist") && prefixes.iter().any(|prefix| name.starts_with(prefix))
            })
        })
        .map(|entry| entry.path())
        .collect();
    paths.sort();
    paths
}

/// Deletes without following a symlink out of the folder being cleaned.
pub fn remove(path: &Path) -> std::io::Result<()> {
    let meta = std::fs::symlink_metadata(path)?;
    if meta.is_dir() {
        std::fs::remove_dir_all(path)
    } else {
        std::fs::remove_file(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::SystemTime;

    #[test]
    fn the_app_owns_only_an_install_recorded_for_its_own_cli() {
        let home = tempfile::tempdir().unwrap();
        let cli = home.path().join("pacer.app/Contents/Resources/pacer");
        std::fs::create_dir_all(cli.parent().unwrap()).unwrap();
        std::fs::write(&cli, b"").unwrap();
        assert!(!owns(home.path(), &cli), "no record");
        crate::owner::write_owner(home.path(), "cli", &cli, SystemTime::now()).unwrap();
        assert!(!owns(home.path(), &cli), "the CLI owns it");
        crate::owner::write_owner(home.path(), "desktop", &home.path().join("other"), SystemTime::now()).unwrap();
        assert!(!owns(home.path(), &cli), "another app's CLI");
        crate::owner::write_owner(home.path(), "desktop", &cli, SystemTime::now()).unwrap();
        assert!(owns(home.path(), &cli));
    }

    #[test]
    fn only_recovery_jobs_of_the_old_updater_are_selected() {
        let listing = "PID\tStatus\tLabel\n-\t0\tcom.pacer.serve\n812\t0\tcom.pacer.update.abc.def-1\n-\t78\tcom.pacer.takeover-recovery.tx_9\n-\t0\tcom.apple.update.x\n-\t0\tcom.pacer.update.bad label\n";
        assert_eq!(recovery_labels(listing, &RECOVERY_PREFIXES), ["com.pacer.update.abc.def-1"]);
        assert!(recovery_labels(listing, &["com.pacer.live.only"]).is_empty());
    }

    #[test]
    fn leftovers_are_the_old_transactions_and_records_and_nothing_else() {
        let home = tempfile::tempdir().unwrap();
        let updates = home.path().join("desktop-updates");
        let id = "a".repeat(64);
        std::fs::create_dir_all(updates.join("native").join(&id).join("tx")).unwrap();
        std::fs::create_dir_all(updates.join("native/takeover/desktop-1")).unwrap();
        std::fs::create_dir_all(updates.join("terminal-1")).unwrap();
        std::fs::write(updates.join(format!("{id}.json")), b"{}").unwrap();
        std::fs::write(updates.join("admission.sqlite"), b"").unwrap();
        let found = leftover_paths(home.path());
        assert_eq!(found, [updates.join(format!("{id}.json")), updates.join("native").join(&id)]);
        for path in &found {
            remove(path).unwrap();
        }
        assert!(leftover_paths(home.path()).is_empty());
        assert!(updates.join("native/takeover/desktop-1").is_dir());
        assert!(updates.join("admission.sqlite").is_file());
        assert!(updates.join("terminal-1").is_dir());
        assert!(leftover_paths(&home.path().join("missing")).is_empty());
    }

    #[test]
    fn removing_a_link_leaves_its_target() {
        let home = tempfile::tempdir().unwrap();
        let target = home.path().join("keep");
        std::fs::create_dir(&target).unwrap();
        std::fs::write(target.join("file"), b"x").unwrap();
        let link = home.path().join("link");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        remove(&link).unwrap();
        assert!(target.join("file").is_file());
    }

    #[test]
    fn recovery_plists_match_by_prefix_only() {
        let agents = tempfile::tempdir().unwrap();
        for name in ["com.pacer.serve.plist", "com.pacer.update.a.b.plist", "com.pacer.takeover-recovery.t.plist", "com.pacer.update.a.txt"] {
            std::fs::write(agents.path().join(name), b"").unwrap();
        }
        assert_eq!(
            recovery_plists(agents.path(), &RECOVERY_PREFIXES),
            [agents.path().join("com.pacer.update.a.b.plist")]
        );
    }

    #[test]
    fn a_takeover_recovery_job_and_its_plist_are_left_alone() {
        let listing = "PID\tStatus\tLabel\n-\t0\tcom.pacer.takeover-recovery.tx_9\n812\t0\tcom.pacer.takeover-recovery.running\n";
        assert!(recovery_labels(listing, &RECOVERY_PREFIXES).is_empty());
        let agents = tempfile::tempdir().unwrap();
        let plist = agents.path().join("com.pacer.takeover-recovery.tx_9.plist");
        std::fs::write(&plist, b"").unwrap();
        assert!(recovery_plists(agents.path(), &RECOVERY_PREFIXES).is_empty());
        assert!(plist.is_file());
    }
}
