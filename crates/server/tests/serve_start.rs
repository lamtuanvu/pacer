#![allow(clippy::unwrap_used)]
//! `pacer serve` starts the same way for signed and unsigned front doors (ADR 0036).
//! The paired native startup that read the signed bundle's metadata is gone, so a
//! release bundle whose `pacer-release.json` has no `nativeTransportAbi` still serves.

use std::collections::HashMap;
use std::time::Duration;

/// Runs the check in a child test process, so the service's home comes from its environment.
#[test]
fn serve_starts_without_paired_native_bundle_metadata() {
    let home = tempfile::tempdir().unwrap();
    // A release-shaped bundle beside nothing: serve must not look for it.
    std::fs::write(
        home.path().join("pacer-release.json"),
        r#"{"schema":1,"bundleId":"dev.pacer.desktop","version":"1.2.3","arch":"aarch64","protocolMajors":[3],"admissionProtocol":1,"rollbackCompatible":true,"cliLayout":"paired"}"#,
    )
    .unwrap();
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "serve_child", "--nocapture"])
        .env("PACER_SERVE_START_CHILD", "1")
        .env("PACER_HOME", home.path())
        .env("PACER_DISCOVERY", "off")
        .status()
        .unwrap();
    assert!(status.success());
}

#[tokio::test]
async fn serve_child() {
    if std::env::var_os("PACER_SERVE_START_CHILD").is_none() {
        return;
    }
    let home = std::path::PathBuf::from(std::env::var_os("PACER_HOME").unwrap());
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    // A core that never announces: it keeps the first line of its stdin, where the front door
    // writes the secrets frame header (no paired native bootstrap channel), and waits.
    let received = home.join("core-stdin");
    let core = vec![
        "/bin/sh".into(),
        "-c".into(),
        format!("head -n 1 > '{}'; sleep 30", received.display()),
    ];
    let env = HashMap::from([
        (
            "PACER_HOME".to_string(),
            home.to_string_lossy().into_owned(),
        ),
        ("PATH".to_string(), "/usr/bin:/bin".to_string()),
    ]);
    let serve = tokio::spawn(pacer_server::run_serve(
        Some(core),
        env,
        port,
        "1.2.3",
        vec!["serve".into()],
    ));
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert!(
        !serve.is_finished(),
        "serve exited at start: {:?}",
        serve.await
    );
    assert!(
        tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .is_ok()
    );
    let header = std::fs::read_to_string(&received).unwrap();
    assert!(
        header.starts_with("pacer-core-secrets/1 "),
        "Core got its secrets frame on stdin, not {header:?}"
    );
    serve.abort();
}
