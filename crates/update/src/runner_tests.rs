#![allow(clippy::unwrap_used)]
use super::*;
#[derive(Default)]
struct Fake {
    calls: Vec<&'static str>,
    warning: bool,
}
impl Effects for Fake {
    fn manifest(&mut self, _: Option<&str>, _: &str) -> Result<(), String> {
        self.calls.push("manifest");
        Ok(())
    }
    fn download(&mut self, _: Option<&str>, _: &str) -> Result<(), String> {
        self.calls.push("download");
        Ok(())
    }
    fn replace(&mut self, _: &str) -> Result<(PathBuf, PathBuf), String> {
        self.calls.push("replace");
        Ok(("/tmp/pacer".into(), "/tmp/pacer.bak".into()))
    }
    fn refresh(&mut self, _: &Path) -> Result<String, String> {
        self.calls.push("refresh");
        Ok(String::new())
    }
    fn restart(&mut self, _: &Path, _: &str) -> Result<bool, String> {
        self.calls.push("restart");
        Ok(true)
    }
    fn restart_warning(&self) -> Option<&str> {
        self.warning.then_some(crate::restart_health::WARNING)
    }
}
#[test]
fn steps_flags_and_preflight() {
    let tmp = tempfile::tempdir().unwrap();
    let mut ctx = Ctx::with(
        tmp.path().into(),
        tmp.path().join("pacer"),
        Default::default(),
        123.0,
    );
    let mut o = Options {
        to: Some("2.0.0".into()),
        ..Options::default()
    };
    let mut fx = Fake::default();
    let mut steps = Vec::new();
    let result = run(&ctx, &o, "1.0.0", &mut fx, &mut |n, s, _| {
        steps.push((n.to_owned(), s.to_owned()));
        Ok(())
    })
    .unwrap();
    assert!(result.starts_with("updated pacer 1.0.0 -> 2.0.0"));
    assert_eq!(
        fx.calls,
        ["manifest", "download", "replace", "refresh", "restart"]
    );
    for name in STEPS {
        assert!(steps.contains(&(name.into(), "passed".into())));
    }
    o.no_restart = true;
    o.no_reinstall = true;
    fx.calls.clear();
    run(&ctx, &o, "1.0.0", &mut fx, &mut |_, _, _| Ok(())).unwrap();
    assert_eq!(fx.calls, ["manifest", "download", "replace"]);
    ctx.env.insert("PACER_ROLE".into(), "executor".into());
    fx.calls.clear();
    assert!(run(&ctx, &o, "1.0.0", &mut fx, &mut |_, _, _| Ok(())).is_err());
    assert!(fx.calls.is_empty());
}
#[test]
fn restart_health_warning_is_in_summary_and_restart_step() {
    let tmp = tempfile::tempdir().unwrap();
    let ctx = Ctx::with(
        tmp.path().into(),
        tmp.path().join("data"),
        Default::default(),
        1.0,
    );
    let o = Options {
        to: Some("2.0.0".into()),
        ..Options::default()
    };
    let mut fx = Fake {
        warning: true,
        ..Fake::default()
    };
    let mut steps = Vec::new();
    let result = run(&ctx, &o, "1.0.0", &mut fx, &mut |n, s, detail| {
        steps.push((n.to_owned(), s.to_owned(), detail.map(str::to_owned)));
        Ok(())
    })
    .unwrap();
    assert!(result.contains(&format!("WARNING: {}", crate::restart_health::WARNING)));
    assert!(!result.contains("restarted pacer serve"));
    assert!(steps.contains(&(
        "Restart".into(),
        "skipped".into(),
        Some(crate::restart_health::WARNING.into())
    )));
    assert!(
        !steps
            .iter()
            .any(|(n, s, _)| n == "Restart" && s == "passed")
    );
}

#[test]
fn delayed_feed_has_release_deadline_for_apply_and_check_deadline_for_check() {
    use std::{
        io::{Read, Write},
        net::TcpListener,
        time::Duration,
    };
    for check in [false, true] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let _ = stream.read(&mut [0; 4096]);
            std::thread::sleep(Duration::from_millis(3300));
            let body = r#"{"version":"2.0.0"}"#;
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        });
        let tmp = tempfile::tempdir().unwrap();
        let ctx = Ctx::with(
            tmp.path().into(),
            tmp.path().join("data"),
            Default::default(),
            1.0,
        );
        let o = Options {
            base: Some(base),
            check,
            ..Options::default()
        };
        let result = run(&ctx, &o, "1.0.0", &mut Fake::default(), &mut |_, _, _| {
            Ok(())
        });
        server.join().unwrap();
        if check {
            assert_eq!(result.unwrap_err(), "update check timed out");
        } else {
            assert!(result.unwrap().contains("updated pacer 1.0.0 -> 2.0.0"));
        }
    }
}
