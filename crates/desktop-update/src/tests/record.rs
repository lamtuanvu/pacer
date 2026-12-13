#![allow(clippy::unwrap_used)]
use super::*;
use std::os::unix::fs::PermissionsExt;

pub(crate) fn home() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
    dir
}

pub(crate) fn candidate(version: &str) -> Candidate {
    Candidate {
        version: version.into(),
        arch: if cfg!(target_arch = "aarch64") {
            Arch::Aarch64
        } else {
            Arch::X86_64
        },
        sha256: "a".repeat(64),
        signature: "signature".into(),
        url: "https://updates.test/pacer.tar.gz".into(),
        protocol_majors: vec![3],
        rollback_compatible: true,
        notes: "notes".into(),
    }
}

#[test]
fn a_missing_record_reads_as_the_initial_record_and_writes_with_compare_and_swap() {
    let home = home();
    let initial = read(home.path(), "inst-1").unwrap();
    assert_eq!(initial, UpdateRecord::initial("inst-1"));
    let saved = write(home.path(), &initial, 0).unwrap();
    assert_eq!(saved.revision, 1);
    // A stale revision is a conflict and changes nothing.
    let stale = write(home.path(), &initial, 0).unwrap_err();
    assert_eq!(stale.code, Code::Conflict);
    assert_eq!(read(home.path(), "inst-1").unwrap().revision, 1);
}

#[test]
fn the_file_is_private_newline_terminated_and_in_typescript_key_order() {
    let home = home();
    write(home.path(), &UpdateRecord::initial("inst-1"), 0).unwrap();
    let dir = home.path().join("desktop-updates");
    let path = dir.join("inst-1.json");
    assert_eq!(
        fs::metadata(&dir).unwrap().permissions().mode() & 0o777,
        0o700
    );
    assert_eq!(
        fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let text = fs::read_to_string(&path).unwrap();
    assert!(text.ends_with("}\n"));
    let keys: Vec<String> = serde_json::from_str::<Value>(&text)
        .unwrap()
        .as_object()
        .unwrap()
        .keys()
        .cloned()
        .collect();
    assert_eq!(
        keys,
        [
            "schema",
            "installationId",
            "revision",
            "phase",
            "candidate",
            "transactionId",
            "requestId",
            "requestedBy",
            "requesterBootId",
            "autoDownload",
            "checkedAt",
            "blockers",
            "downloadedBytes",
            "totalBytes",
            "failedVersion",
            "error",
            "requestHistory"
        ]
    );
}

#[test]
fn n9_an_open_state_directory_is_refused_not_tightened() {
    let home = home();
    let dir = home.path().join("desktop-updates");
    fs::create_dir(&dir).unwrap();
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(
        read(home.path(), "inst-1").unwrap_err().code,
        Code::NotAllowed
    );
    assert!(write(home.path(), &UpdateRecord::initial("inst-1"), 0).is_err());
    assert_eq!(
        fs::metadata(&dir).unwrap().permissions().mode() & 0o777,
        0o755
    );
}

#[test]
fn n9_a_created_state_directory_is_0700_whatever_the_umask() {
    let home = home();
    // A TypeScript-created home has the same 0700 directory; a fresh one is created 0700.
    state_dir(home.path(), true).unwrap();
    let mode = fs::metadata(home.path().join("desktop-updates"))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o700);
}

#[test]
fn a_crash_before_the_rename_leaves_the_last_durable_record() {
    let home = home();
    let saved = write(home.path(), &UpdateRecord::initial("inst-1"), 0).unwrap();
    let mut next = saved.clone();
    next.auto_download = false;
    let crashed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let hook = |_: &Path| panic!("crash before rename");
        let _ = write_with(home.path(), &next, saved.revision, Some(&hook));
    }));
    assert!(crashed.is_err());
    let after = read(home.path(), "inst-1").unwrap();
    assert_eq!(after, saved);
    assert_eq!(stored_ids(home.path()), ["inst-1"]);
    // The next writer still succeeds against the durable revision.
    assert_eq!(
        write(home.path(), &next, saved.revision).unwrap().revision,
        2
    );
}

#[test]
fn history_is_append_only_and_a_legacy_lock_fails_closed() {
    let home = home();
    let mut value = UpdateRecord::initial("inst-1");
    value.request_history.push(Receipt {
        request_id: "req-1".into(),
        action: Action::Check,
        fingerprint: fingerprint(&[]),
        transaction_id: None,
    });
    let saved = write(home.path(), &value, 0).unwrap();
    let mut erased = saved.clone();
    erased.request_history.clear();
    assert_eq!(
        write(home.path(), &erased, 1).unwrap_err().code,
        Code::Conflict
    );
    fs::write(home.path().join("desktop-updates/inst-1.lock"), "").unwrap();
    assert_eq!(
        write(home.path(), &saved, 1).unwrap_err().code,
        Code::Conflict
    );
}

#[test]
fn invalid_records_fail_closed_and_additive_keys_are_ignored() {
    let mut value = UpdateRecord::initial("inst-1").to_value();
    value["futureKey"] = Value::Bool(true);
    assert!(parse_record(&value).is_ok());
    let mut ready = UpdateRecord::initial("inst-1");
    ready.phase = Phase::Ready;
    // Ready without a complete download is invalid.
    assert!(parse_record(&ready.to_value()).is_err());
    ready.candidate = Some(candidate("1.1.0"));
    ready.total_bytes = Some(10);
    ready.downloaded_bytes = 10;
    assert!(parse_record(&ready.to_value()).is_ok());
    // Waiting needs the restart receipt bound to its transaction and requester.
    let mut waiting = ready.clone();
    waiting.phase = Phase::Waiting;
    assert!(parse_record(&waiting.to_value()).is_err());
    let mut bad = UpdateRecord::initial("inst-1").to_value();
    bad["schema"] = Value::from(2);
    assert!(parse_record(&bad).is_err());
    let mut url = ready.to_value();
    url["candidate"]["url"] = Value::from("not a url");
    assert!(parse_record(&url).is_err());
}

#[test]
fn a_record_file_that_is_a_link_or_shared_is_refused() {
    let home = home();
    write(home.path(), &UpdateRecord::initial("inst-1"), 0).unwrap();
    let path = home.path().join("desktop-updates/inst-1.json");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
    assert_eq!(
        read(home.path(), "inst-1").unwrap_err().code,
        Code::NotAllowed
    );
    fs::remove_file(&path).unwrap();
    std::os::unix::fs::symlink(home.path().join("elsewhere.json"), &path).unwrap();
    assert!(read(home.path(), "inst-1").is_err());
}

#[test]
fn path_traversal_ids_are_refused() {
    let home = home();
    for id in ["../x", "a/b", "", ".hidden", "x".repeat(129).as_str()] {
        assert_eq!(read(home.path(), id).unwrap_err().code, Code::InvalidInput);
    }
}
