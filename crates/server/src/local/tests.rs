#![allow(clippy::unwrap_used)]
use super::*;

#[test]
fn local_client_answers_native_ops_without_starting_core() {
    let home = tempfile::tempdir().unwrap();
    let env = HashMap::from([
        ("HOME".into(), home.path().display().to_string()),
        (
            "PACER_HOME".into(),
            home.path().join(".pacer").display().to_string(),
        ),
    ]);
    let client = LocalClient::start(
        vec!["/nonexistent/pacer-core".into()],
        env,
        LocalCaller { human: false },
    )
    .unwrap();
    let hello = client.hello().unwrap();
    assert!(hello["protocol"].as_str().unwrap().starts_with("3."));
    let r = client.call("version.get", json!({})).unwrap();
    // `version.get` returns `{pacer, protocol}` at HEAD (meta_ops).
    assert!(r["pacer"].is_string());
}

#[test]
fn local_caller_auth_is_set_in_process_only() {
    let home = tempfile::tempdir().unwrap();
    let env = HashMap::from([
        ("HOME".into(), home.path().display().to_string()),
        (
            "PACER_HOME".into(),
            home.path().join(".pacer").display().to_string(),
        ),
        ("PACER_INTERNAL_MSG_CALLER_AUTH".into(), "app".into()),
    ]);
    let client = LocalClient::start(
        vec!["/nonexistent/pacer-core".into()],
        env,
        LocalCaller { human: false },
    )
    .unwrap();
    assert_eq!(client.debug_caller_auth(), None);
}
