#![allow(clippy::unwrap_used)]
//! Directory trees (`fs.tree`) under the Rust process owner: Core answers every
//! request on the call it was granted to, as the TypeScript host does.

use pacer_plugin_runtime::NativeHostSession;
use serde_json::Value;
use std::{fs, os::unix::fs::PermissionsExt, path::Path, process::Stdio, time::Duration};
use tokio::{io::AsyncWriteExt, process::Command};

/// Run `test/fixtures/tree-calls.ts` as Core; an empty key is the TypeScript host.
async fn tree_calls(pacer_home: &Path, env: &[(String, String)], key: &str, order: &str) -> Value {
    let mut child = Command::new("bun")
        .arg("test/fixtures/tree-calls.ts")
        .arg(order)
        .current_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."))
        .env_remove("PACER_HOST_SOCKET")
        .envs(env.iter().cloned())
        .env("PACER_HOME", pacer_home)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    stdin.write_all(key.as_bytes()).await.unwrap();
    drop(stdin);
    let output = tokio::time::timeout(Duration::from_secs(60), child.wait_with_output())
        .await
        .unwrap()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

fn private_home() -> tempfile::TempDir {
    let home = tempfile::tempdir().unwrap();
    fs::set_permissions(home.path(), fs::Permissions::from_mode(0o700)).unwrap();
    home
}

#[tokio::test]
async fn overlapping_calls_see_only_their_own_trees_as_in_the_typescript_host() {
    // Whichever call starts first.
    for order in ["a,b", "b,a"] {
        overlapping(order).await;
    }
}

async fn overlapping(order: &str) {
    let off_home = private_home();
    let off = tree_calls(off_home.path(), &[], "", order).await;

    let home = private_home();
    let (session, env) = NativeHostSession::start(home.path()).unwrap();
    let key = session.key().to_hex();
    let on = tree_calls(home.path(), &env, &key, order).await;
    // The owner, not Core, ran the plugin.
    let pid = session.owner().lock().await.terminate("fx-trees").await;
    session.shutdown().await;
    pid.unwrap();

    let seen = |label: &str| {
        on["seen"]
            .as_array()
            .unwrap()
            .iter()
            .find(|line| line[0] == label)
            .unwrap_or_else(|| panic!("no {label} in {on}"))
            .clone()
    };
    for label in [
        "a with b's tree",
        "b with a's tree",
        "a's tree after its call, from b",
    ] {
        assert_eq!(seen(label)[2][0], "capability_denied", "{on}");
    }
    for label in ["a after its call", "b after its call"] {
        assert_eq!(seen(label)[1], "refused", "{on}");
    }
    assert_eq!(on["made"], serde_json::json!(["a"]));
    assert_eq!(on, off);
}
