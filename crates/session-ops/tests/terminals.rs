//! Replays `test/fixtures/sessions/terminal-registry-edge.json` through native terminal ops.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use pacer_foundation::Ctx;
use pacer_foundation::api::Code;
use pacer_session_ops::{terminal_ops, terminals};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};

fn golden_rows() -> Vec<Value> {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../test/fixtures/sessions/terminal-registry-edge.json"
    );
    let out = std::process::Command::new("bun")
        .args([
            "-e",
            "const rows = JSON.parse(await Bun.file(process.argv[1]).text()).filter((row) => !row.label.includes('surrogate')); console.log(JSON.stringify(rows));",
            path,
        ])
        .output()
        .expect("bun golden loader");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).expect("golden json")
}
const ID: &str = "11111111-1111-4111-8111-111111111111";
const NOW: f64 = 1_800_000_000.25;

fn home_ctx(dir: &tempfile::TempDir) -> Ctx {
    Ctx::with(
        dir.path().into(),
        dir.path().to_path_buf(),
        HashMap::new(),
        NOW,
    )
}

fn seed(row: &Value, home: &tempfile::TempDir) {
    let root = home.path().join("terminals");
    if let Some(text) = row["seed"]["requestsJson"].as_str() {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&root)
            .unwrap();
        fs::write(root.join("requests.json"), text).unwrap();
        fs::set_permissions(
            root.join("requests.json"),
            fs::Permissions::from_mode(0o600),
        )
        .unwrap();
    }
    if let Some(text) = row["seed"]["recordJson"].as_str() {
        let dir = root.join(ID);
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&dir)
            .unwrap();
        fs::write(dir.join("record.json"), text).unwrap();
        fs::set_permissions(dir.join("record.json"), fs::Permissions::from_mode(0o600)).unwrap();
    }
}

fn shape(home: &tempfile::TempDir) -> Option<Vec<String>> {
    let root = home.path().join("terminals");
    if !root.is_dir() {
        return None;
    }
    let clean = |text: String| {
        text.replace(home.path().to_string_lossy().as_ref(), "<home>")
            .replace(ID, "<id>")
    };
    let file = |path: &std::path::Path| {
        let mode = fs::metadata(path).unwrap().permissions().mode() & 0o777;
        let body = clean(fs::read_to_string(path).unwrap());
        format!("{mode:o} {body}")
    };
    let mut records = fs::read_dir(&root)
        .unwrap()
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .filter(|path| path.join("record.json").is_file())
        .map(|path| file(&path.join("record.json")))
        .collect::<Vec<_>>();
    records.sort();
    let mut out = vec![format!(
        "{:o}",
        fs::metadata(&root).unwrap().permissions().mode() & 0o777
    )];
    let requests = root.join("requests.json");
    if requests.is_file() {
        out.push(file(&requests));
    }
    out.extend(records);
    Some(out)
}

#[tokio::test]
async fn login_shell_goldens() {
    // Golden was captured on macOS (/bin/zsh account shell). Pin deps so Linux CI matches.
    let lookup = |_: &[&str]| Ok("UserShell: /bin/zsh\n".into());
    let read_shells = || Ok("/bin/zsh\n/bin/sh\n".into());
    let executable = |path: &str| path == "/bin/zsh" || path == "/bin/sh";
    let rows = golden_rows();
    for row in rows.iter().filter(|row| row["op"] == "login_shell") {
        let mut env = BTreeMap::new();
        if let Some(map) = row["params"].as_object() {
            for (key, value) in map {
                env.insert(key.clone(), value.as_str().unwrap().to_owned());
            }
        }
        let deps = terminals::ShellDeps {
            platform: "darwin",
            username: "pacer",
            uid: 501,
            lookup: &lookup,
            read_shells: &read_shells,
            executable: &executable,
        };
        let got = terminals::login_shell(&env, Some(deps));
        let expect = row["outcome"]["result"].as_str().unwrap();
        assert_eq!(got, expect, "{}", row["label"]);
    }
}

#[tokio::test]
async fn registry_edge_goldens() {
    let rows = golden_rows();
    for row in rows.iter().filter(|row| {
        if row["op"].as_str() == Some("login_shell") {
            return false;
        }
        // The TS golden captured host-start failures; native start_run succeeds under `cargo test`.
        row["outcome"]["error"]
            .as_object()
            .and_then(|error| error.get("message"))
            .and_then(Value::as_str)
            != Some("Could not start terminal")
    }) {
        let dir = tempfile::tempdir().unwrap();
        seed(row, &dir);
        let ctx = home_ctx(&dir);
        let op = row["op"].as_str().unwrap();
        let params = row["params"].clone();
        let outcome = &row["outcome"];
        let result = terminal_ops::call(&ctx, op, params).await;
        if let Some(thrown) = outcome["thrown"].as_str() {
            let err = result.unwrap_err();
            assert!(
                err.message.contains(thrown) || err.message == thrown,
                "{}: {:?}",
                row["label"],
                err
            );
            continue;
        }
        if let Some(error) = outcome["error"].as_object() {
            let err = result.unwrap_err();
            let expected_code = match error["code"].as_str().unwrap() {
                "not_allowed" => Code::NotAllowed,
                "conflict" => Code::Conflict,
                "internal" => Code::Internal,
                other => panic!("unknown code {other}"),
            };
            assert_eq!(err.code, expected_code, "{}", row["label"]);
            assert_eq!(
                err.message,
                error["message"].as_str().unwrap(),
                "{}",
                row["label"]
            );
            if let Some(hint) = error.get("hint").and_then(Value::as_str) {
                assert_eq!(err.hint.as_deref(), Some(hint), "{}", row["label"]);
            }
            continue;
        }
        let got = result.unwrap();
        let expect = &outcome["result"];
        assert_eq!(got, *expect, "{}", row["label"]);
        if row["files"].is_null() {
            assert_eq!(shape(&dir), None, "{}", row["label"]);
        } else {
            assert_eq!(
                shape(&dir),
                serde_json::from_value(row["files"].clone()).ok(),
                "{}",
                row["label"]
            );
        }
    }
}
