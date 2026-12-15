#![allow(clippy::unwrap_used)]
use super::*;
use crate::liveness::marker_path;
use std::collections::HashMap;

fn ctx(dir: &tempfile::TempDir, env: &[(&str, &str)]) -> Ctx {
    let env = env
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect::<HashMap<_, _>>();
    Ctx::with(
        dir.path().into(),
        dir.path().join(".pacer"),
        env,
        1_700_000_000.0,
    )
}

async fn run(
    dir: &tempfile::TempDir,
    env: &[(&str, &str)],
    op: &str,
    params: Value,
) -> Result<Value, CoreError> {
    call(&ctx(dir, env), op, params).await
}

#[tokio::test]
async fn enforcement_and_assistant_identities_are_refused_before_the_params() {
    let dir = tempfile::tempdir().unwrap();
    let valid = json!({"request_id": "one", "kind": "shell", "cwd": "/"});
    // A well-formed grant token: `pag_` + 64 hex, so the refusal is the op-name rule, not the
    // format check. 68 chars, "pag_" + "a"*64.
    let well_formed = format!("pag_{}", "a".repeat(64));
    // Every param shape, valid or not, is refused with the identity error before the schema runs.
    for op in [
        "terminal.list",
        "terminal.create",
        "terminal.rename",
        "terminal.close",
    ] {
        for params in [json!({}), json!({ "x": 1 }), json!([]), valid.clone()] {
            let assistant = run(
                &dir,
                &[("PACER_ASSISTANT_GRANT", well_formed.as_str())],
                op,
                params.clone(),
            )
            .await
            .unwrap_err();
            assert_eq!(
                (assistant.code, assistant.message.as_str()),
                (
                    Code::NotAllowed,
                    "An assistant grant runs assistant.tool only."
                )
            );
            let enforced = run(&dir, &[("PACER_ENFORCEMENT_TOKEN", "pet_x")], op, params)
                .await
                .unwrap_err();
            assert_eq!(
                (enforced.code, enforced.message.as_str()),
                (
                    Code::NotAllowed,
                    "Enforcement identity only reports a native child denial"
                )
            );
        }
    }
    // A malformed `pag_` is refused by the format check before the op-name rule.
    let malformed = run(
        &dir,
        &[("PACER_ASSISTANT_GRANT", "pag_x")],
        "terminal.list",
        json!({}),
    )
    .await
    .unwrap_err();
    assert_eq!(
        (malformed.code, malformed.message.as_str()),
        (Code::NotAllowed, "Invalid assistant grant")
    );
    // An empty enforcement token is not an enforcement identity: the schema still runs first.
    let listed = run(
        &dir,
        &[("PACER_ENFORCEMENT_TOKEN", "")],
        "terminal.list",
        json!({ "x": 1 }),
    )
    .await
    .unwrap_err();
    assert_eq!(listed.code, Code::InvalidInput);
}

/// The marker is the on-disk baseline the TypeScript liveness pump reads; its format must
/// stay in sync with `src/terminal/workspace.ts`.
fn marker(c: &Ctx, id: &str) -> Value {
    let bytes = fs::read(marker_path(c, id)).unwrap();
    quoted::parse_file(&bytes).unwrap()
}

#[tokio::test]
async fn create_rename_and_close_publish_terminal_entity_events() {
    let dir = tempfile::tempdir().unwrap();
    let c = ctx(&dir, &[]);
    let id = "11111111-1111-4111-8111-111111111111";
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(c.pacer_home.join("terminals").join(id))
        .unwrap();
    write_stored(
        &c,
        id,
        &serde_json::from_value(json!({
            "id": id, "kind": "shell", "title": "shell", "cwd": "/", "createdAt": 1, "rev": 1, "state": "running"
        }))
        .unwrap(),
    )
    .unwrap();

    call(
        &c,
        "terminal.rename",
        json!({"id": id, "title": "Renamed", "expect_rev": 1}),
    )
    .await
    .unwrap();
    let events = pacer_store::read_outbox_since(&c, 0.0).unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["envelope"]["data"]["kind"], "terminal");
    assert_eq!(events[0]["envelope"]["data"]["id"], id);
    assert_eq!(
        marker(&c, id),
        json!({"live": false, "exit": Value::Null, "rev": 2})
    );

    // This synthetic terminal never spawned a host. Supply the confirmed stop
    // receipt required by stop_run; a missing PID alone is not a successful stop.
    fs::write(c.pacer_home.join("terminals").join(id).join("exit"), "0").unwrap();
    call(&c, "terminal.close", json!({"id": id, "expect_rev": 2}))
        .await
        .unwrap();
    let events = pacer_store::read_outbox_since(&c, 0.0).unwrap();
    assert_eq!(events.len(), 2);
    assert_eq!(
        events[1]["envelope"]["data"],
        json!({"kind": "terminal", "id": id, "removed": true})
    );
    assert_eq!(marker(&c, id), json!({"removed": true}));
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(
        fs::metadata(marker_path(&c, id))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
}
