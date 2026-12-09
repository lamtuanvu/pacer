//! The service follows the app (ADR 0034).
//!
//! When this app owns the installation, the bundled CLI's `service install` is the one
//! action that registers, loads and restarts the service on this app's version. Nothing
//! an old updater left behind is consulted first; this module deletes those leftovers.
use std::path::{Path, PathBuf};

/// Labels of the old updater's recovery jobs. Production labels carry a transaction id.
pub const RECOVERY_PREFIXES: [&str; 1] = ["com.pacer.update."];
/// Label prefix of the old service takeover's recovery jobs, `<prefix><transaction id>`.
/// Since ADR 0036 there is no takeover transaction, so these are leftovers too.
pub const TAKEOVER_RECOVERY_PREFIX: &str = "com.pacer.takeover-recovery.";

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

/// `<bundle>.app/Contents/Resources/pacer`: the CLI inside a desktop app bundle.
fn bundle_cli(path: &Path) -> bool {
    let resources = path.parent();
    let contents = resources.and_then(Path::parent);
    let bundle = contents.and_then(Path::parent);
    path.file_name().is_some_and(|name| name == "pacer")
        && resources.and_then(Path::file_name).is_some_and(|name| name == "Resources")
        && contents.and_then(Path::file_name).is_some_and(|name| name == "Contents")
        && bundle.and_then(Path::extension).is_some_and(|ext| ext == "app")
}

/// `/Volumes/<name>/...` whose volume is not mounted now: the path may come back.
fn on_unmounted_volume(path: &Path) -> bool {
    use std::path::Component;
    let mut parts = path.components();
    match (parts.next(), parts.next(), parts.next()) {
        (Some(Component::RootDir), Some(Component::Normal(volumes)), Some(Component::Normal(name)))
            if volumes == "Volumes" =>
        {
            !Path::new("/Volumes").join(name).exists()
        }
        _ => false,
    }
}

/// The user moved the app. When the recorded owner is the desktop app and the CLI it names
/// no longer exists, this app (a desktop bundle's CLI) takes the record for its own path and
/// returns true. A record whose CLI still exists belongs to another copy of the app: it is
/// left alone. So is a record on an external volume that is only unmounted.
/// A copy that runs translocated or from a read-only volume (`location` is set) never takes
/// the record: its path does not last, as the service side also refuses
/// (`native-service-owner.ts`).
pub fn reclaim_moved(
    pacer_home: &Path,
    bundled_cli: &Path,
    location: Option<crate::app_update::Location>,
    now: std::time::SystemTime,
) -> Result<bool, String> {
    if location.is_some() || bundled_cli.components().any(|part| part.as_os_str() == "AppTranslocation") {
        return Ok(false);
    }
    let Some(record) = crate::owner::read_owner(pacer_home) else {
        return Ok(false);
    };
    let recorded = Path::new(&record.executable);
    if record.owner != "desktop"
        || recorded == bundled_cli
        || std::fs::symlink_metadata(recorded).is_ok()
        || on_unmounted_volume(recorded)
        || !bundle_cli(bundled_cli)
        || !bundled_cli.is_file()
    {
        return Ok(false);
    }
    crate::owner::claim_desktop_ownership(pacer_home, bundled_cli, now).map(|()| true)
}

/// The label prefixes of this installation's old recovery jobs, `com.pacer.update.<id>.`,
/// for the installation ids that have a transaction folder under this `PACER_HOME`. Jobs of
/// another pacer home on the same account are never matched.
pub fn recovery_prefixes(pacer_home: &Path) -> Vec<String> {
    let mut prefixes: Vec<String> = std::fs::read_dir(pacer_home.join("desktop-updates/native"))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| entry.file_name().to_str().map(str::to_owned))
        .filter(|name| name.len() == 64 && installation_entry(name))
        .map(|id| format!("{}{id}.", RECOVERY_PREFIXES[0]))
        .collect();
    prefixes.sort();
    prefixes
}

/// The old takeover transactions' folder under this `PACER_HOME`.
pub fn takeover_dir(pacer_home: &Path) -> PathBuf {
    pacer_home.join("desktop-updates/native/takeover")
}

/// The recovery job labels of the old takeover transactions recorded under this
/// `PACER_HOME`. Another pacer home's jobs are never named.
pub fn takeover_labels(pacer_home: &Path) -> Vec<String> {
    let mut labels: Vec<String> = std::fs::read_dir(takeover_dir(pacer_home))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| entry.file_name().to_str().map(str::to_owned))
        .filter(|tx| {
            !tx.is_empty()
                && tx.len() <= 128
                && tx.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        })
        .map(|tx| format!("{TAKEOVER_RECOVERY_PREFIX}{tx}"))
        .collect();
    labels.sort();
    labels
}

/// The labels in `launchctl list` output that are exactly one of `labels`.
pub fn loaded_labels(listing: &str, labels: &[String]) -> Vec<String> {
    listing
        .lines()
        .filter_map(|line| line.split('\t').nth(2))
        .map(str::trim)
        .filter(|label| labels.iter().any(|wanted| wanted == label))
        .map(str::to_owned)
        .collect()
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

/// Installations under `PACER_HOME/desktop-updates/native` with a transaction that may still
/// be running: its journal is not terminal and its files changed within
/// `logic::MAINTENANCE_HARD_LIMIT` (`logic::leftover_in_flight`). Cleanup leaves these alone;
/// after that they are leftovers like any other. Only the journal's `state` is read.
pub fn unfinished_installations(pacer_home: &Path, now: std::time::SystemTime) -> Vec<String> {
    let dirs = |dir: &Path| -> Vec<PathBuf> {
        std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
            .map(|entry| entry.path())
            .collect()
    };
    let mut ids: Vec<String> = dirs(&pacer_home.join("desktop-updates/native"))
        .into_iter()
        .filter_map(|path| {
            let id = path.file_name()?.to_str()?.to_owned();
            (id.len() == 64 && installation_entry(&id)).then_some((id, path))
        })
        .filter(|(_, path)| {
            dirs(path).iter().any(|transaction| {
                let finished = transaction_finished(&transaction.join("journal.json"));
                let changed = std::iter::once(transaction.clone())
                    .chain(["journal.json", "prepared.json"].map(|name| transaction.join(name)))
                    .filter_map(|path| std::fs::symlink_metadata(path).and_then(|meta| meta.modified()).ok())
                    .max();
                let age = changed.map_or(std::time::Duration::MAX, |changed| {
                    now.duration_since(changed).unwrap_or(std::time::Duration::ZERO)
                });
                crate::logic::leftover_in_flight(finished, age)
            })
        })
        .map(|(id, _)| id)
        .collect();
    ids.sort();
    ids
}

/// Whether a transaction's journal records a terminal state. A missing, oversized or
/// unreadable journal counts as unfinished.
fn transaction_finished(journal: &Path) -> bool {
    use std::io::Read;
    let mut bytes = Vec::new();
    let read = std::fs::File::open(journal).and_then(|file| file.take(1_048_576).read_to_end(&mut bytes));
    read.is_ok()
        && serde_json::from_slice::<serde_json::Value>(&bytes).is_ok_and(|value| {
            matches!(value.get("state").and_then(serde_json::Value::as_str), Some("committed" | "restored" | "recovery-failed"))
        })
}

/// An old updater's per-installation folder or record: a 64-digit hex installation id.
fn installation_entry(name: &str) -> bool {
    let id = name.strip_suffix(".json").unwrap_or(name);
    id.len() == 64 && id.bytes().all(|b| b.is_ascii_hexdigit())
}

/// What to delete under `PACER_HOME/desktop-updates`: the transaction folders and update
/// records of the old updater. The admission database stays; the takeover folder is
/// deleted separately, once its recovery jobs are gone (`takeover_dir`).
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

/// The installation id in a recovery job label `com.pacer.update.<id>.<rest>`.
pub fn label_installation(label: &str) -> Option<&str> {
    let id = label.strip_prefix(RECOVERY_PREFIXES[0])?.split('.').next()?;
    (id.len() == 64 && installation_entry(id)).then_some(id)
}

/// `paths` without the folders, records and job files of `keep`: installations whose
/// recovery job could not be unloaded keep them, so the next launch finds the job again.
pub fn without_installations(paths: Vec<PathBuf>, keep: &[String]) -> Vec<PathBuf> {
    paths
        .into_iter()
        .filter(|path| {
            let name = path.file_name().and_then(|name| name.to_str()).unwrap_or_default();
            !keep.iter().any(|id| {
                name == id.as_str()
                    || name.strip_suffix(".json") == Some(id.as_str())
                    || name.starts_with(&format!("{}{id}.", RECOVERY_PREFIXES[0]))
            })
        })
        .collect()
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
    fn a_transaction_still_running_is_not_a_leftover() {
        let home = tempfile::tempdir().unwrap();
        let native = home.path().join("desktop-updates/native");
        let transaction = |id: &str| native.join(id).join("tx1");
        let cases = [
            ("a", Some("restoring"), true),
            ("b", Some("verifying"), true),
            ("c", Some("committed"), false),
            ("d", Some("restored"), false),
            ("e", Some("recovery-failed"), false),
            ("f", None, true),
        ];
        for (letter, state, _) in cases {
            let dir = transaction(&letter.repeat(64));
            std::fs::create_dir_all(&dir).unwrap();
            if let Some(state) = state {
                std::fs::write(dir.join("journal.json"), format!(r#"{{"state":"{state}"}}"#)).unwrap();
            }
        }
        let now = SystemTime::now();
        // Fresh folders whose journal is unfinished or missing are in flight; terminal ones are
        // leftovers at once.
        let expected: Vec<String> =
            cases.iter().filter(|(_, _, kept)| *kept).map(|(letter, _, _)| letter.repeat(64)).collect();
        assert_eq!(unfinished_installations(home.path(), now), expected);
        // Idle ten minutes, everything is a leftover, whatever its recovery job does.
        let later = now + std::time::Duration::from_secs(601);
        assert!(unfinished_installations(home.path(), later).is_empty());
    }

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
    fn a_moved_app_reclaims_the_installation_but_a_second_copy_does_not() {
        let home = tempfile::tempdir().unwrap();
        let cli = |app: &str| home.path().join(app).join("Contents/Resources/pacer");
        let moved = cli("Moved/pacer.app");
        std::fs::create_dir_all(moved.parent().unwrap()).unwrap();
        std::fs::write(&moved, b"").unwrap();
        // The record names the old place, which no longer exists: the user moved the app.
        crate::owner::write_owner(home.path(), "desktop", &cli("Old/pacer.app"), SystemTime::now()).unwrap();
        assert!(!owns(home.path(), &moved));
        assert_eq!(reclaim_moved(home.path(), &moved, None, SystemTime::now()), Ok(true));
        assert!(owns(home.path(), &moved));
        assert_eq!(reclaim_moved(home.path(), &moved, None, SystemTime::now()), Ok(false), "already the owner");

        // Two apps: the recorded one still exists, so this copy takes nothing.
        let other = cli("Other/pacer.app");
        std::fs::create_dir_all(other.parent().unwrap()).unwrap();
        std::fs::write(&other, b"").unwrap();
        assert_eq!(reclaim_moved(home.path(), &other, None, SystemTime::now()), Ok(false));
        assert!(owns(home.path(), &moved));

        // A CLI owner, or a CLI outside an app bundle, is never replaced.
        crate::owner::write_owner(home.path(), "cli", &cli("Gone/pacer.app"), SystemTime::now()).unwrap();
        assert_eq!(reclaim_moved(home.path(), &moved, None, SystemTime::now()), Ok(false));
        crate::owner::write_owner(home.path(), "desktop", &cli("Gone/pacer.app"), SystemTime::now()).unwrap();
        let loose = home.path().join("bin/pacer");
        std::fs::create_dir_all(loose.parent().unwrap()).unwrap();
        std::fs::write(&loose, b"").unwrap();
        assert_eq!(reclaim_moved(home.path(), &loose, None, SystemTime::now()), Ok(false));
        let missing = tempfile::tempdir().unwrap();
        assert_eq!(reclaim_moved(missing.path(), &moved, None, SystemTime::now()), Ok(false), "no record");
    }

    #[test]
    fn a_translocated_or_read_only_copy_and_an_unmounted_owner_are_not_reclaimed() {
        use crate::app_update::Location;
        let home = tempfile::tempdir().unwrap();
        let cli = |app: &str| home.path().join(app).join("Contents/Resources/pacer");
        let gone = cli("Old/pacer.app");
        crate::owner::write_owner(home.path(), "desktop", &gone, SystemTime::now()).unwrap();
        for app in ["Downloads/pacer.app", "AppTranslocation/ABC/d/pacer.app"] {
            let copy = cli(app);
            std::fs::create_dir_all(copy.parent().unwrap()).unwrap();
            std::fs::write(&copy, b"").unwrap();
        }
        let translocated = cli("AppTranslocation/ABC/d/pacer.app");
        assert_eq!(reclaim_moved(home.path(), &translocated, None, SystemTime::now()), Ok(false));
        let copy = cli("Downloads/pacer.app");
        for location in [Location::Translocated, Location::ReadOnly] {
            assert_eq!(reclaim_moved(home.path(), &copy, Some(location), SystemTime::now()), Ok(false));
        }
        // The owner is on an external volume that is not mounted: it may come back.
        let unmounted = Path::new("/Volumes/pacer-test-volume-that-is-not-mounted/pacer.app/Contents/Resources/pacer");
        assert!(on_unmounted_volume(unmounted));
        assert!(!on_unmounted_volume(&gone), "not under /Volumes");
        crate::owner::write_owner(home.path(), "desktop", unmounted, SystemTime::now()).unwrap();
        assert_eq!(reclaim_moved(home.path(), &copy, None, SystemTime::now()), Ok(false));
        // A gone owner on a normal path is reclaimed by a copy that is placed to stay.
        crate::owner::write_owner(home.path(), "desktop", &gone, SystemTime::now()).unwrap();
        assert_eq!(reclaim_moved(home.path(), &copy, None, SystemTime::now()), Ok(true));
    }

    #[test]
    fn an_installation_whose_job_stays_loaded_keeps_its_folder_until_the_next_launch() {
        let ours = "a".repeat(64);
        let other = "c".repeat(64);
        let label = format!("com.pacer.update.{ours}.recovery");
        assert_eq!(label_installation(&label), Some(ours.as_str()));
        assert_eq!(label_installation("com.pacer.update.short.recovery"), None);
        assert_eq!(label_installation("com.pacer.takeover-recovery.x"), None);
        let home = Path::new("/pacer-home/desktop-updates");
        let paths = vec![
            home.join("native").join(&ours),
            home.join(format!("{ours}.json")),
            home.join("native").join(&other),
            home.join(format!("{other}.json")),
            PathBuf::from(format!("/agents/com.pacer.update.{ours}.recovery.plist")),
            PathBuf::from(format!("/agents/com.pacer.update.{other}.recovery.plist")),
        ];
        let kept = without_installations(paths, &[ours.clone()]);
        assert_eq!(
            kept,
            vec![
                home.join("native").join(&other),
                home.join(format!("{other}.json")),
                PathBuf::from(format!("/agents/com.pacer.update.{other}.recovery.plist")),
            ]
        );
    }

    #[test]
    fn only_this_installations_recovery_jobs_are_selected() {
        let home = tempfile::tempdir().unwrap();
        let ours = "a".repeat(64);
        let theirs = "b".repeat(64);
        assert!(recovery_prefixes(home.path()).is_empty(), "nothing to clean, nothing booted out");
        std::fs::create_dir_all(home.path().join("desktop-updates/native").join(&ours)).unwrap();
        std::fs::create_dir_all(home.path().join("desktop-updates/native/takeover")).unwrap();
        let prefixes = recovery_prefixes(home.path());
        assert_eq!(prefixes, [format!("com.pacer.update.{ours}.")]);
        let prefixes: Vec<&str> = prefixes.iter().map(String::as_str).collect();
        let listing = format!("PID\tStatus\tLabel\n-\t0\tcom.pacer.update.{ours}.tx-1\n-\t0\tcom.pacer.update.{theirs}.tx-2\n-\t0\tcom.pacer.serve\n");
        assert_eq!(recovery_labels(&listing, &prefixes), [format!("com.pacer.update.{ours}.tx-1")]);
        let agents = tempfile::tempdir().unwrap();
        for id in [&ours, &theirs] {
            std::fs::write(agents.path().join(format!("com.pacer.update.{id}.tx.plist")), b"").unwrap();
        }
        assert_eq!(
            recovery_plists(agents.path(), &prefixes),
            [agents.path().join(format!("com.pacer.update.{ours}.tx.plist"))]
        );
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
    fn takeover_leftovers_are_named_only_for_this_pacer_home() {
        let home = tempfile::tempdir().unwrap();
        assert!(takeover_labels(home.path()).is_empty());
        let takeover = takeover_dir(home.path());
        std::fs::create_dir_all(takeover.join("desktop-1-99")).unwrap();
        std::fs::create_dir_all(takeover.join("bad label")).unwrap();
        let labels = takeover_labels(home.path());
        assert_eq!(labels, ["com.pacer.takeover-recovery.desktop-1-99"]);
        let listing = "PID\tStatus\tLabel\n-\t0\tcom.pacer.takeover-recovery.desktop-1-99\n-\t0\tcom.pacer.takeover-recovery.desktop-1-999\n-\t0\tcom.pacer.takeover-recovery.other\n-\t0\tcom.pacer.serve\n";
        assert_eq!(loaded_labels(listing, &labels), ["com.pacer.takeover-recovery.desktop-1-99"]);
    }

    #[test]
    fn the_update_cleanup_alone_leaves_takeover_jobs_to_their_own_step() {
        let listing = "PID\tStatus\tLabel\n-\t0\tcom.pacer.takeover-recovery.tx_9\n812\t0\tcom.pacer.takeover-recovery.running\n";
        assert!(recovery_labels(listing, &RECOVERY_PREFIXES).is_empty());
        let agents = tempfile::tempdir().unwrap();
        let plist = agents.path().join("com.pacer.takeover-recovery.tx_9.plist");
        std::fs::write(&plist, b"").unwrap();
        assert!(recovery_plists(agents.path(), &RECOVERY_PREFIXES).is_empty());
        assert!(plist.is_file());
    }
}
