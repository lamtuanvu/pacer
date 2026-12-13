use super::*;

fn binding() -> Value {
    json!({"schema":1,"commandId":"c-1","installationId":"inst","transactionId":"tx-1","revision":3,"nonce":"a".repeat(64)})
}

fn hello() -> Value {
    json!({"schema":1,"kind":"hello","nonce":"b".repeat(64),"challenge":"c".repeat(64),"version":"1.2.3","role":"helper"})
}

#[test]
fn the_socket_path_is_the_helpers_hash_of_home_port_and_uid() {
    let temp = tempfile::tempdir().unwrap_or_else(|_| unreachable!());
    let home = temp.path().canonicalize().unwrap_or_default();
    let path = socket_path(Path::new("/private/tmp/pacer-native-501"), &home, 7433, 501)
        .unwrap_or_default();
    let digest = Sha256::digest(format!("{}\n7433\n501", home.display()).as_bytes());
    let key: String = digest.iter().take(16).map(|b| format!("{b:02x}")).collect();
    assert_eq!(
        path,
        PathBuf::from(format!("/private/tmp/pacer-native-501/{key}.sock"))
    );
    assert!(socket_path(Path::new("/x"), &home, 0, 501).is_err());
    assert_eq!(
        runtime_root(501),
        PathBuf::from("/private/tmp/pacer-native-501")
    );
}

#[test]
fn hello_is_strict() {
    let parsed = parse_hello(&hello());
    assert_eq!(parsed.map(|h| h.role), Some(Role::Helper));
    for (key, value) in [
        ("role", json!("cli")),
        ("nonce", json!("B".repeat(64))),
        ("challenge", json!("short")),
        ("version", json!("")),
        ("schema", json!(2)),
        ("extra", json!(1)),
        ("ticket", json!({"schema":1})),
        ("adoption", json!("plan")),
    ] {
        let mut changed = hello();
        changed[key] = value;
        assert!(parse_hello(&changed).is_none(), "{key}");
    }
    let mut ticket = hello();
    ticket["role"] = json!("desktop");
    ticket["ticket"] = json!({"schema":1,"installationId":"inst","transactionId":"tx-1","launchId":"d".repeat(64),"nativeSessionId":"s-1","nonce":"d".repeat(64),"service":{"pid":1,"bootId":"b","birth":"1:2"},"serviceVersion":"1.0.0","desktopVersion":"1.0.0","protocol":3});
    assert!(parse_hello(&ticket).is_some_and(|h| h.ticket.is_some()));
    ticket["ticket"]["nonce"] = json!("e".repeat(64));
    assert!(parse_hello(&ticket).is_none());
}

#[test]
fn requests_are_strict_per_kind() {
    let base = |kind: &str| json!({"schema":1,"kind":kind,"sessionId":"s-1","sequence":1});
    assert!(parse_request(&base("heartbeat")).is_some());
    assert!(parse_request(&base("teleport")).is_none());
    let mut zero = base("heartbeat");
    zero["sequence"] = json!(0);
    assert!(parse_request(&zero).is_none());
    let mut context = base("helper-context");
    assert!(parse_request(&context).is_none());
    context["binding"] = binding();
    let parsed = parse_request(&context);
    assert_eq!(parsed.and_then(|r| r.binding).map(|b| b.revision), Some(3));
    let mut extra = context.clone();
    extra["binding"]["path"] = json!("/etc");
    assert!(parse_request(&extra).is_none());
    let mut release = base("release-reservation");
    release["binding"] = binding();
    release["expected"] = Value::Null;
    assert!(parse_request(&release).is_some());
    release["expected"] = json!({"pid":0,"bootId":"b","birth":"1"});
    assert!(parse_request(&release).is_none());
    let mut adoption = base("adoption-context");
    adoption["binding"] = binding();
    assert!(parse_request(&adoption).is_none());
    adoption["transactionKind"] = json!("adoption");
    assert!(parse_request(&adoption).is_some());
    let mut ready = base("desktop-ready");
    ready["validStateRead"] = json!(true);
    ready["protocol"] = json!(3);
    ready["serviceVersion"] = json!("1.0.0");
    ready["proof"] = Value::Null;
    assert!(parse_request(&ready).is_some());
    ready["protocol"] = json!(2);
    assert!(parse_request(&ready).is_none());
    assert_eq!(request_role("helper-context"), Some(Role::Helper));
    assert_eq!(request_role("op"), Some(Role::Desktop));
    assert_eq!(request_role("heartbeat"), None);
}
