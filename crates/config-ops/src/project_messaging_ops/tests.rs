#![allow(clippy::unwrap_used)]
use super::*;

fn message(op: &str, params: Value) -> String {
    parse(op, params).unwrap_err().message
}

#[test]
fn param_issues_match_zod_text_and_order() {
    let get = "project.messaging.get";
    let remove = "project.messaging.remove";
    let set = "project.messaging.set";
    assert_eq!(
        message(get, json!({"x":1})),
        "repo: Invalid input: expected string, received undefined; params: Unrecognized key: \"x\""
    );
    assert_eq!(
        message(get, json!("x")),
        "params: Invalid input: expected object, received string"
    );
    assert_eq!(
        message(get, json!({"repo":"a/b/c","x":1,"y":2})),
        "params: Unrecognized keys: \"x\", \"y\""
    );
    assert_eq!(
        message(get, json!({"repo":"a".repeat(4097)})),
        "repo: Too big: expected string to have <=4096 characters"
    );
    assert!(parse(get, json!({"repo":"\u{1F600}".repeat(2049)})).is_ok());
    assert_eq!(
        message(
            remove,
            json!({"repo":"a/b/c","expect_rev":-9007199254740992.0})
        ),
        "expect_rev: Too small: expected int to be >=-9007199254740991; expect_rev: Too small: expected number to be >=0; expect_rev: Too small: expected int to be >=-9007199254740991"
    );
    assert_eq!(
        message(remove, json!({"repo":"a/b/c","expect_rev":1e300})),
        "expect_rev: Too big: expected int to be <=9007199254740991; expect_rev: Too big: expected int to be <=9007199254740991"
    );
    assert_eq!(
        message(remove, json!({"repo":"a/b/c","expect_rev":1.5})),
        "expect_rev: Invalid input: expected int, received number"
    );
    assert_eq!(
        message(set, json!({"b":1,"a":2})),
        "repo: Invalid input: expected string, received undefined; expect_rev: Invalid input: expected number, received undefined; rules: Invalid input: expected array, received undefined; params: Unrecognized keys: \"b\", \"a\""
    );
    assert_eq!(
        message(
            set,
            json!({"repo":"a/b/c","expect_rev":0,"rules":[],"max_turns":-1e18})
        ),
        "max_turns: Too small: expected int to be >=-9007199254740991; max_turns: Too small: expected number to be >0"
    );
    assert_eq!(
        message(
            set,
            json!({"repo":"a/b/c","expect_rev":0,"rules":vec![json!({"effect":"allow"}); 51]})
        ),
        "rules: Too big: expected array to have <=50 items"
    );
}

#[test]
fn set_params_normalize_to_schema_order() {
    let p = parse(
        "project.messaging.set",
        json!({"liveness":{"nudge_in_modes":["strict"],"interval_s":10.0},"max_turns":5,"rules":[{"limits":{"confirm":true,"per_minute":2},"effect":"deny","relation":["self"]}],"expect_rev":0,"repo":"a/b/c"}),
    )
    .unwrap();
    assert_eq!(
        serde_json::to_string(&p).unwrap(),
        r#"{"repo":"a/b/c","expect_rev":0,"rules":[{"effect":"deny","relation":["self"],"limits":{"per_minute":2,"confirm":true}}],"max_turns":5,"liveness":{"interval_s":10,"nudge_in_modes":["strict"]}}"#
    );
}

#[tokio::test]
async fn an_unusable_file_is_invalid_and_names_the_file() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = Ctx::with(
        dir.path().into(),
        dir.path().into(),
        Default::default(),
        1.0,
    );
    std::fs::write(dir.path().join("project-messaging.json"), "{}").unwrap();
    let error = project_messaging_get(&ctx, json!({"repo":"github.com/a/b"}))
        .await
        .unwrap_err();
    assert_eq!(error.code, Code::InvalidInput);
    assert!(error.message.contains("project-messaging.json"));
    let bad = json!({"repo":"github.com/a/b","expect_rev":0,"rules":[{"effect":"maybe"}]});
    let error = project_messaging_set(&ctx, bad).await.unwrap_err();
    assert_eq!(error.message, "rules: Invalid input");
}

#[tokio::test]
async fn relative_repo_is_rejected_like_typescript() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = Ctx::with(
        dir.path().into(),
        dir.path().into(),
        Default::default(),
        1.0,
    );
    let error = project_messaging_get(&ctx, json!({"repo":"checkout"}))
        .await
        .unwrap_err();
    assert_eq!(
        error.message,
        "repo must be an absolute path or a repository key"
    );
    assert!(error.hint.is_none());
}
