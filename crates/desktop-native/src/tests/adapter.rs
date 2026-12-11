use super::*;
use crate::RELEASE_IDENTIFIERS as IDS;

fn fixture() -> Value {
    serde_json::from_str(include_str!(
        "../../../../test/fixtures/desktop-update/adapter-wire.json"
    ))
    .unwrap_or(Value::Null)
}

fn list(key: &str) -> Vec<Value> {
    fixture()[key].as_array().cloned().unwrap_or_default()
}

#[test]
fn the_shared_fixture_commands_round_trip_byte_for_byte_in_value() {
    let commands = list("commands");
    assert_eq!(commands.len(), 5);
    for value in commands {
        let parsed = parse_command(&value, &IDS);
        assert!(parsed.is_some(), "{value}");
        let parsed = parsed.unwrap_or_else(|| unreachable!());
        assert_eq!(parsed.to_value(), value);
    }
}

#[test]
fn the_shared_fixture_rejected_commands_are_refused_and_checks_carry_their_channel() {
    for case in list("rejectedCommands") {
        assert!(
            parse_command(&case["command"], &IDS).is_none(),
            "{}",
            case["case"]
        );
    }
    for case in list("acceptedChecks") {
        let parsed = parse_command(&case["command"], &IDS).map(|c| c.command);
        let expected: Channel = serde_json::from_value(case["channel"].clone()).unwrap_or_default();
        assert_eq!(
            parsed,
            Some(Command::Check { channel: expected }),
            "{}",
            case["case"]
        );
    }
}

#[test]
fn the_shared_fixture_frames_parse_and_the_continuation_matches() {
    let frames: Vec<_> = list("frames")
        .iter()
        .map(|f| parse_frame(f, &IDS))
        .collect();
    assert!(frames.iter().all(Option::is_some));
    let kinds: Vec<_> = frames.iter().flatten().map(|f| f.kind.name()).collect();
    assert_eq!(kinds, ["hello", "prepared", "authorized", "outcome"]);
    let first = frames.first().cloned().flatten();
    let binding = first.map(|f| f.binding);
    let continuation = binding.and_then(|b| install_authorization(&b, "tx-1", &"b".repeat(64)));
    assert_eq!(continuation.as_ref(), list("continuations").first());
}

#[test]
fn frames_with_extra_keys_missing_nullables_or_foreign_identity_are_refused() {
    let hello = list("frames").first().cloned().unwrap_or(Value::Null);
    let mut extra = hello.clone();
    extra["path"] = json!("/etc/passwd");
    assert!(parse_frame(&extra, &IDS).is_none());
    let mut missing = hello.clone();
    missing.as_object_mut().map(|o| o.remove("transactionId"));
    assert!(parse_frame(&missing, &IDS).is_none());
    let mut foreign = hello.clone();
    foreign["bundleId"] = json!("dev.pacer.desktop.fixture");
    assert!(parse_frame(&foreign, &IDS).is_none());
    assert!(parse_frame(&foreign, &crate::FIXTURE_IDENTIFIERS).is_some());
    let mut sequence = hello.clone();
    sequence["sequence"] = json!(MAX_SAFE_INTEGER + 1);
    assert!(parse_frame(&sequence, &IDS).is_none());
    let mut nonce = hello;
    nonce["nonce"] = json!("C".repeat(64));
    assert!(parse_frame(&nonce, &IDS).is_none());
    let prepared = list("frames").get(1).cloned().unwrap_or(Value::Null);
    let mut other = prepared;
    other["reservationId"] = json!("tx-2");
    assert!(parse_frame(&other, &IDS).is_none());
}

#[test]
fn a_command_the_helper_would_refuse_is_invalid_before_it_is_sent() {
    let install = list("commands").get(2).cloned().unwrap_or(Value::Null);
    let parsed = parse_command(&install, &IDS);
    let Some(mut command) = parsed else {
        unreachable!("fixture install parses")
    };
    if let Command::Install { candidate, .. } = &mut command.command {
        candidate.rollback_compatible = false;
    }
    assert!(!command.valid(&IDS));
    let mut http = install.clone();
    http["candidate"]["url"] = json!("http://example.invalid/x");
    assert!(parse_command(&http, &IDS).is_none());
    let mut relative = install;
    relative["target"]["appPath"] = json!("pacer.app");
    assert!(parse_command(&relative, &IDS).is_none());
}

#[test]
fn bootstrap_matches_what_the_helper_accepts() {
    let service = ProcessIdentity {
        pid: 123,
        boot_id: "boot".into(),
        birth: "1:2".into(),
    };
    let ok = Bootstrap::new(
        "/tmp/private-home".into(),
        7433,
        service.clone(),
        "/tmp/pacer".into(),
    );
    assert!(ok.valid());
    let value = serde_json::to_value(&ok).unwrap_or(Value::Null);
    assert_eq!(
        value,
        json!({"schema":1,"kind":"helper-bootstrap","home":"/tmp/private-home","port":7433,"service":{"pid":123,"bootId":"boot","birth":"1:2"},"executable":"/tmp/pacer"})
    );
    for bad in [
        Bootstrap::new(
            "relative".into(),
            7433,
            service.clone(),
            "/tmp/pacer".into(),
        ),
        Bootstrap::new("/a/../b".into(), 7433, service.clone(), "/tmp/pacer".into()),
        Bootstrap::new("/a".into(), 0, service.clone(), "/tmp/pacer".into()),
        Bootstrap::new(
            "/a".into(),
            1,
            ProcessIdentity { pid: 0, ..service },
            "/tmp/pacer".into(),
        ),
    ] {
        assert!(!bad.valid());
    }
}
