use super::*;
use pacer_sessions::{
    process_evidence::Evidence,
    version::{ProcessIdentity, write_session_version},
};

fn pending(dir: &Path, pid: u32, boot: &str, birth: &str) {
    fs::write(dir.join("pid"), pid.to_string()).unwrap();
    fs::write(
        dir.join("cleanup-pending.json"),
        json!({"pid":pid}).to_string(),
    )
    .unwrap();
    Evidence::read(pid as i32)
        .unwrap()
        .save(&dir.join("host.identity"))
        .unwrap();
    write_session_version(
        dir,
        HOST_VERSION,
        Some(ProcessIdentity {
            pid: pid as u64,
            boot_id: boot.into(),
            birth: birth.into(),
        }),
    )
    .unwrap();
}

#[tokio::test]
async fn cleanup_after_reboot_settles_failed_even_when_numeric_pids_exist() {
    let root = tempfile::tempdir().unwrap();
    let (pid, boot, birth) = WorkLease::current_process_identity().unwrap();
    // Existing durable session.version identity seam: simulate the prior boot.
    pending(root.path(), pid as u32, &format!("old-{boot}"), &birth);
    fs::write(root.path().join("child"), pid.to_string()).unwrap();
    Evidence::read(pid as i32)
        .unwrap()
        .save(&root.path().join("child.identity"))
        .unwrap();
    let result = stop_run_recovered(root.path(), pid as i64, 0)
        .await
        .unwrap();
    assert_eq!(result.code, 127);
    assert!(!root.path().join("cleanup-pending.json").exists());
}

#[tokio::test]
async fn cleanup_reused_host_and_child_pids_stay_pending_without_signalling() {
    let root = tempfile::tempdir().unwrap();
    let (pid, boot, _) = WorkLease::current_process_identity().unwrap();
    pending(root.path(), pid as u32, &boot, "previous-start");
    let mut old = Evidence::read(pid as i32).unwrap();
    old.birth = "previous-start".into();
    old.save(&root.path().join("host.identity")).unwrap();
    old.save(&root.path().join("child.identity")).unwrap();
    fs::write(root.path().join("child"), pid.to_string()).unwrap();
    assert!(
        stop_run_recovered(root.path(), pid as i64, 0)
            .await
            .is_err()
    );
    assert!(root.path().join("cleanup-pending.json").exists());
    assert!(!root.path().join("exit").exists());
}

#[test]
fn cleanup_dead_leaders_with_surviving_descendant_stays_pending() {
    use std::os::unix::process::CommandExt;
    struct Descendant(i32);
    impl Drop for Descendant {
        fn drop(&mut self) {
            let _ = nix::sys::signal::kill(
                nix::unistd::Pid::from_raw(self.0),
                nix::sys::signal::Signal::SIGKILL,
            );
        }
    }
    let root = tempfile::tempdir().unwrap();
    let (_, boot, birth) = WorkLease::current_process_identity().unwrap();
    let mut host = Command::new("/bin/sleep")
        .arg("30")
        .process_group(0)
        .spawn()
        .unwrap();
    pending(root.path(), host.id(), &boot, &birth);
    let mut child = Command::new("/bin/sh")
        .args(["-c", "sleep 60 & echo $! > \"$1\"; wait", "fixture"])
        .arg(root.path().join("descendant"))
        .process_group(0)
        .spawn()
        .unwrap();
    fs::write(root.path().join("child"), child.id().to_string()).unwrap();
    Evidence::read(child.id() as i32)
        .unwrap()
        .save(&root.path().join("child.identity"))
        .unwrap();
    let end = Instant::now() + Duration::from_secs(5);
    while !root.path().join("descendant").exists() {
        assert!(Instant::now() < end);
        std::thread::sleep(Duration::from_millis(10));
    }
    let descendant = Descendant(
        fs::read_to_string(root.path().join("descendant"))
            .unwrap()
            .trim()
            .parse()
            .unwrap(),
    );
    assert_eq!(
        Evidence::read(descendant.0).unwrap().parent,
        child.id() as i32
    );
    host.kill().unwrap();
    host.wait().unwrap();
    child.kill().unwrap();
    child.wait().unwrap();
    assert!(
        !crate::cleanup::settle(root.path()).unwrap(),
        "surviving group member lost"
    );
    assert!(root.path().join("cleanup-pending.json").exists());
    assert!(!root.path().join("exit").exists());
}

#[test]
fn cleanup_reused_group_ids_stay_pending() {
    use std::os::unix::process::CommandExt;
    for reused in ["host", "child"] {
        let root = tempfile::tempdir().unwrap();
        let (_, boot, birth) = WorkLease::current_process_identity().unwrap();
        let mut host = Command::new("/bin/sleep")
            .arg("30")
            .process_group(0)
            .spawn()
            .unwrap();
        pending(root.path(), host.id(), &boot, &birth);
        fs::write(root.path().join("child"), host.id().to_string()).unwrap();
        Evidence::read(host.id() as i32)
            .unwrap()
            .save(&root.path().join("child.identity"))
            .unwrap();
        host.kill().unwrap();
        host.wait().unwrap();
        // Simulate numeric group reuse without relying on OS PID wraparound.
        let path = root.path().join(format!("{reused}.identity"));
        let mut saved = Evidence::load(&path).unwrap();
        saved.group = Evidence::read(std::process::id() as i32).unwrap().group;
        saved.save(&path).unwrap();
        assert!(
            !crate::cleanup::settle(root.path()).unwrap(),
            "reused {reused} group accepted"
        );
        assert!(!root.path().join("exit").exists());
    }
}

#[tokio::test]
async fn cleanup_dead_host_without_child_evidence_stays_ambiguous() {
    let root = tempfile::tempdir().unwrap();
    let (_, boot, birth) = WorkLease::current_process_identity().unwrap();
    let mut host = Command::new("/bin/sleep").arg("30").spawn().unwrap();
    let pid = host.id();
    pending(root.path(), pid, &boot, &birth);
    host.kill().unwrap();
    host.wait().unwrap();
    assert!(
        stop_run_recovered(root.path(), pid as i64, 0)
            .await
            .is_err()
    );
    assert!(root.path().join("cleanup-pending.json").exists());
}

#[tokio::test]
async fn cleanup_dead_host_with_matching_live_child_stays_pending() {
    let root = tempfile::tempdir().unwrap();
    let (_, boot, birth) = WorkLease::current_process_identity().unwrap();
    let mut host = Command::new("/bin/sleep").arg("30").spawn().unwrap();
    let pid = host.id();
    pending(root.path(), pid, &boot, &birth);
    host.kill().unwrap();
    host.wait().unwrap();
    let child = std::process::id();
    fs::write(root.path().join("child"), child.to_string()).unwrap();
    Evidence::read(child as i32)
        .unwrap()
        .save(&root.path().join("child.identity"))
        .unwrap();
    assert!(
        stop_run_recovered(root.path(), pid as i64, 0)
            .await
            .is_err()
    );
    assert!(root.path().join("cleanup-pending.json").exists());
    assert!(!root.path().join("exit").exists());
}
