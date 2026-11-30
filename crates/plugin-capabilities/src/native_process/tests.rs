#![allow(clippy::unwrap_used)]
use super::*;
use crate::{NativeWrite, SpawnCapture, WriteResource};
use std::collections::HashMap;

#[test]
fn ask_mode_minimal_environment_passes_user_and_logname() {
    let ambient: HashMap<String, String> = [
        ("HOME", "/tmp/home"),
        ("PATH", "/bin"),
        ("USER", "ada"),
        ("LOGNAME", "ada"),
        ("HTTPS_PROXY", "http://proxy"),
        ("PRIVATE_TOKEN", "hidden"),
    ]
    .into_iter()
    .map(|(k, v)| (k.into(), v.into()))
    .collect();
    for name in ["opencode", "claude", "codex"] {
        let env = minimal_environment(&ambient, name);
        assert_eq!(env.get("USER").map(String::as_str), Some("ada"), "{name}");
        assert_eq!(
            env.get("LOGNAME").map(String::as_str),
            Some("ada"),
            "{name}"
        );
        assert_eq!(
            env.get("HTTPS_PROXY").map(String::as_str),
            Some("http://proxy"),
            "{name}"
        );
        assert!(!env.contains_key("PRIVATE_TOKEN"), "{name}");
    }
    let generic = minimal_environment(&ambient, "generic-tool");
    assert!(!generic.contains_key("USER"));
    assert!(!generic.contains_key("LOGNAME"));
    assert!(!generic.contains_key("HTTPS_PROXY"));
}

struct Root(PathBuf);
impl Drop for Root {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn capture_after_the_call_deadline_never_publishes() {
    let root = Root(std::env::temp_dir().join(format!("pacer-capture-{}", uuid::Uuid::new_v4())));
    fs::create_dir(&root.0).unwrap();
    let path = |name: &str| root.0.join(name).to_string_lossy().into_owned();
    let resource = |name| WriteResource {
        path: path(name),
        kind: "file".into(),
        operations: vec!["write".into()],
    };
    let mut capture = NativeWrite::prepare(&root.0, &[resource("out"), resource("err")]).unwrap();
    let paths = SpawnCapture {
        stdout: path("out"),
        stderr: path("err"),
    };
    let expired = publish_capture(&mut capture, &paths, [b"late", b"late"], Instant::now());
    assert!(matches!(
        expired,
        Err(BrokerError::Authority(AuthorityError::Expired))
    ));
    assert_eq!(fs::read_dir(&root.0).unwrap().count(), 0);
    let live = Instant::now() + Duration::from_secs(5);
    publish_capture(&mut capture, &paths, [b"out", b"err"], live).unwrap();
    assert_eq!(fs::read(root.0.join("out")).unwrap(), b"out");
    assert_eq!(fs::read(root.0.join("err")).unwrap(), b"err");
}
