//! A child that outlived a killed service is found by the next start and killed.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::result_large_err)]
mod support;
use pacer_plugin_registry::sweep;
use std::{fs, os::unix::fs::PermissionsExt, process::Command, time::Duration};
use support::Fx;

fn alive(pid: u32) -> bool {
    pacer_exec::procs::lookup(i32::try_from(pid).unwrap()).is_some_and(|p| !p.is_dead())
}

#[test]
fn sweep_kills_a_recorded_survivor_and_spares_a_reused_pid() {
    let fx = Fx::new();
    let dir = fx.install("fx-stubborn");
    // A plugin that ignores EOF on stdin.
    let entry = dir.join("run.sh");
    fs::write(&entry, "#!/bin/sh\nwhile :; do sleep 1; done\n").unwrap();
    fs::set_permissions(&entry, fs::Permissions::from_mode(0o755)).unwrap();
    let mut child = Command::new(&entry).spawn().unwrap();
    let pid = child.id();
    std::thread::sleep(Duration::from_millis(300));
    assert!(alive(pid));
    sweep::record(&fx.ctx.pacer_home, "fx-stubborn", Some(pid), &entry);
    let mode = fs::metadata(fx.ctx.pacer_home.join("run/plugins/fx-stubborn.json"))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600);
    let killed = sweep::sweep(&fx.ctx.pacer_home);
    assert_eq!(killed, ["fx-stubborn"]);
    let _ = child.wait();
    assert!(!alive(pid));

    // A record whose pid now belongs to something else is dropped, not signalled.
    let mut other = Command::new("sleep").arg("300").spawn().unwrap();
    sweep::record(&fx.ctx.pacer_home, "fx-stubborn", Some(other.id()), &entry);
    assert!(sweep::sweep(&fx.ctx.pacer_home).is_empty());
    assert!(alive(other.id()));
    other.kill().unwrap();
    let _ = other.wait();
    assert!(
        !fx.ctx
            .pacer_home
            .join("run/plugins/fx-stubborn.json")
            .exists()
    );
}

#[test]
fn sweep_spares_an_unrelated_process_that_names_the_entry() {
    let fx = Fx::new();
    let dir = fx.install("fx-reused");
    let entry = dir.join("run.sh");
    // An unrelated process whose command line ends in the entry path (an editor, a pager).
    let mut other = Command::new("sh")
        .args(["-c", "while :; do sleep 1; done"])
        .arg(&entry)
        .spawn()
        .unwrap();
    std::thread::sleep(Duration::from_millis(300));
    // The record as a dead plugin's would be: same pid, another start time.
    let body = format!(
        "{{\"pid\":{},\"birth\":1,\"entry\":\"{}\"}}",
        other.id(),
        entry.display()
    );
    let run = fx.ctx.pacer_home.join("run/plugins");
    fs::create_dir_all(&run).unwrap();
    fs::write(run.join("fx-reused.json"), body).unwrap();
    assert!(sweep::sweep(&fx.ctx.pacer_home).is_empty());
    assert!(alive(other.id()));
    // A record with no start time is never acted on either.
    fs::write(
        run.join("fx-reused.json"),
        format!(
            "{{\"pid\":{},\"entry\":\"{}\"}}",
            other.id(),
            entry.display()
        ),
    )
    .unwrap();
    assert!(sweep::sweep(&fx.ctx.pacer_home).is_empty());
    assert!(alive(other.id()));
    other.kill().unwrap();
    let _ = other.wait();
}
