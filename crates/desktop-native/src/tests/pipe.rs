use super::*;
use crate::RELEASE_IDENTIFIERS as IDS;
use crate::adapter::{Binding, Candidate, Installation, Outcome, Ownership};
use serde_json::{Value, json};
use std::os::unix::net::UnixStream;
use std::sync::Arc;
use std::sync::atomic::AtomicI32;

/// Exit code shared with the fake helper thread; i32::MIN while running.
struct FakeProcess(Arc<AtomicI32>, Arc<AtomicBool>);
impl HelperProcess for FakeProcess {
    fn try_exit(&mut self) -> std::io::Result<Option<i32>> {
        let code = self.0.load(Ordering::SeqCst);
        Ok((code != i32::MIN).then_some(code))
    }
    fn abort(&mut self) {
        self.1.store(true, Ordering::SeqCst);
    }
}

fn identity() -> HelperIdentity {
    HelperIdentity {
        version: "1.0.0".into(),
        bundle_id: IDS.app.into(),
        arch: Arch::Aarch64,
    }
}

fn candidate() -> Candidate {
    Candidate {
        version: "1.1.0".into(),
        arch: Arch::Aarch64,
        sha256: "a".repeat(64),
        signature: "sig".into(),
        url: "https://example.invalid/1.1.0.tar.gz".into(),
        protocol_majors: vec![3],
        rollback_compatible: true,
        notes: String::new(),
    }
}

fn install() -> AdapterCommand {
    let target = Installation {
        id: "inst".into(),
        app_path: "/Applications/pacer.app".into(),
        bundle_id: IDS.app.into(),
        owner_uid: 501,
        arch: Arch::Aarch64,
        pacer_home: "/tmp/home".into(),
        port: 7433,
        service_label: "com.pacer.serve".into(),
        ownership: Ownership::Managed,
        version: "1.0.0".into(),
    };
    let binding = Binding::fresh("inst", Some("tx-1"), 4).unwrap_or_else(|_| unreachable!());
    AdapterCommand {
        binding,
        command: Command::Install {
            candidate: candidate(),
            target,
        },
    }
}

fn frame(binding: &Binding, sequence: u64, kind: Value) -> Value {
    let mut value = serde_json::to_value(binding).unwrap_or(Value::Null);
    value["sequence"] = json!(sequence);
    if let (Some(object), Some(extra)) = (value.as_object_mut(), kind.as_object()) {
        object.extend(extra.clone());
    }
    value
}

/// Runs `script` as the helper side, with its stdout and stdin.
fn run_with(
    command: &AdapterCommand,
    authorize: bool,
    script: impl FnOnce(&mut UnixStream, &mut UnixStream, &Binding) -> i32 + Send + 'static,
) -> (Result<AdapterFrame, AdapterError>, bool, Vec<Value>) {
    let (service_in, mut helper_in) = UnixStream::pair().unwrap_or_else(|_| unreachable!());
    let (mut helper_out, service_out) = UnixStream::pair().unwrap_or_else(|_| unreachable!());
    let exit = Arc::new(AtomicI32::new(i32::MIN));
    let aborted = Arc::new(AtomicBool::new(false));
    let binding = command.binding.clone();
    let code = exit.clone();
    let helper = std::thread::spawn(move || {
        let mut received = Vec::new();
        let _ = helper_in.set_read_timeout(Some(Duration::from_secs(5)));
        if let Ok(Some(value)) = frame::read_value(&mut helper_in) {
            received.push(value);
        }
        let status = script(&mut helper_out, &mut helper_in, &binding);
        drop(helper_out);
        code.store(status, Ordering::SeqCst);
        received
    });
    let pipe = HelperPipe {
        identity: identity(),
        input: Box::new(service_in),
        output: Box::new(service_out),
        process: Box::new(FakeProcess(exit, aborted.clone())),
    };
    let mut options = Options::for_command(&command.command);
    options.timeout = Duration::from_secs(5);
    let mut grant = |_: &Prepared| authorize;
    if command.command.authorizes() {
        options.authorize = Some(&mut grant);
    }
    let result = run(pipe, command, &IDS, options);
    let received = helper.join().unwrap_or_default();
    (result, aborted.load(Ordering::SeqCst), received)
}

fn read_continuation(input: &mut UnixStream) -> Option<Value> {
    frame::read_value(input).ok().flatten()
}

fn send(out: &mut UnixStream, value: &Value) {
    let _ = frame::write_value(out, value);
}

fn hello_frame(binding: &Binding) -> Value {
    frame(
        binding,
        0,
        json!({"kind":"hello","version":"1.0.0","bundleId":IDS.app,"arch":"aarch64"}),
    )
}

fn prepared(binding: &Binding, kind: &str, sequence: u64) -> Value {
    frame(
        binding,
        sequence,
        json!({"kind":kind,"reservationId":"tx-1","journalSha256":"b".repeat(64)}),
    )
}

#[test]
fn a_successful_install_is_authorised_and_committed() {
    let (result, aborted, received) = run_with(&install(), true, |out, input, binding| {
        send(out, &hello_frame(binding));
        send(out, &prepared(binding, "prepared", 1));
        let continuation = read_continuation(input);
        assert_eq!(
            continuation.as_ref().map(|c| c["kind"].clone()),
            Some(json!("authorize-install"))
        );
        send(out, &prepared(binding, "authorized", 2));
        send(
            out,
            &frame(binding, 3, json!({"kind":"outcome","outcome":"committed"})),
        );
        0
    });
    assert_eq!(
        result.map(|f| f.kind),
        Ok(FrameKind::Outcome(Outcome::Committed))
    );
    assert!(!aborted);
    assert_eq!(
        received.first().map(|c| c["command"].clone()),
        Some(json!("install"))
    );
}

#[test]
fn a_failed_install_reports_restored() {
    let (result, _, _) = run_with(&install(), true, |out, input, binding| {
        send(out, &hello_frame(binding));
        send(out, &prepared(binding, "prepared", 1));
        let _ = read_continuation(input);
        send(out, &prepared(binding, "authorized", 2));
        send(
            out,
            &frame(binding, 3, json!({"kind":"outcome","outcome":"restored"})),
        );
        0
    });
    assert_eq!(
        result.map(|f| f.kind),
        Ok(FrameKind::Outcome(Outcome::Restored))
    );
}

#[test]
fn a_helper_closing_before_authorisation_leaves_no_handoff_and_is_aborted() {
    let (result, aborted, _) = run_with(&install(), true, |out, _input, binding| {
        send(out, &hello_frame(binding));
        1
    });
    let error = result.err();
    assert_eq!(
        error.map(|e| (e.reason, e.handoff)),
        Some((Failure::Closed, Handoff::None))
    );
    assert!(aborted);
    let (result, _, _) = run_with(&install(), false, |out, _input, binding| {
        send(out, &hello_frame(binding));
        send(out, &prepared(binding, "prepared", 1));
        0
    });
    assert_eq!(
        result.err().map(|e| (e.reason, e.handoff)),
        Some((Failure::Cancelled, Handoff::None))
    );
}

#[test]
fn a_helper_closing_after_the_authorisation_is_uncertain_and_kept() {
    let (result, aborted, _) = run_with(&install(), true, |out, input, binding| {
        send(out, &hello_frame(binding));
        send(out, &prepared(binding, "prepared", 1));
        let _ = read_continuation(input);
        0
    });
    assert_eq!(
        result.err().map(|e| (e.reason, e.handoff)),
        Some((Failure::Closed, Handoff::Uncertain))
    );
    assert!(!aborted);
}

/// The frames a misbehaving helper sends for one binding.
type Frames = Box<dyn Fn(&Binding) -> Vec<Value> + Send>;

#[test]
fn foreign_bindings_skipped_sequences_and_wrong_hellos_are_protocol_errors() {
    let cases: Vec<(Check, Frames)> = vec![
        (
            Check::Binding,
            Box::new(|b: &Binding| {
                let mut other = b.clone();
                other.nonce = "d".repeat(64);
                vec![hello_frame(&other)]
            }),
        ),
        (
            Check::Sequence,
            Box::new(|b: &Binding| {
                vec![frame(
                    b,
                    1,
                    json!({"kind":"hello","version":"1.0.0","bundleId":IDS.app,"arch":"aarch64"}),
                )]
            }),
        ),
        (
            Check::Identity,
            Box::new(|b: &Binding| {
                vec![frame(
                    b,
                    0,
                    json!({"kind":"hello","version":"9.9.9","bundleId":IDS.app,"arch":"aarch64"}),
                )]
            }),
        ),
        (
            Check::Hello,
            Box::new(|b: &Binding| vec![prepared(b, "prepared", 0)]),
        ),
        (
            Check::Order,
            Box::new(|b: &Binding| vec![hello_frame(b), prepared(b, "authorized", 1)]),
        ),
        (
            Check::Schema,
            Box::new(|b: &Binding| vec![json!({"kind":"hello","nonce":b.nonce})]),
        ),
    ];
    for (check, frames) in cases {
        let (result, aborted, _) = run_with(&install(), true, move |out, _input, binding| {
            for value in frames(binding) {
                send(out, &value);
            }
            std::thread::sleep(Duration::from_millis(200));
            0
        });
        let error = result.err();
        assert_eq!(
            error.map(|e| e.reason),
            Some(Failure::Protocol),
            "{check:?}"
        );
        assert_eq!(
            error.and_then(|e| e.rejection).map(|r| r.check),
            Some(check)
        );
        assert!(aborted);
        assert!(
            error
                .and_then(|e| e.log_line("install"))
                .is_some_and(|l| !l.contains(&"c".repeat(64)))
        );
    }
}

#[test]
fn a_check_returns_its_candidate_and_a_remote_error_is_remote() {
    let binding = Binding::fresh("inst", None, 2).unwrap_or_else(|_| unreachable!());
    let check = AdapterCommand {
        binding,
        command: Command::Check {
            channel: crate::adapter::Channel::Nightly,
        },
    };
    let (result, _, received) = run_with(&check, false, |out, _input, binding| {
        send(out, &hello_frame(binding));
        send(
            out,
            &frame(
                binding,
                1,
                json!({"kind":"checked","candidate":candidate()}),
            ),
        );
        0
    });
    assert_eq!(
        result.map(|f| f.kind),
        Ok(FrameKind::Checked {
            candidate: Some(candidate())
        })
    );
    assert_eq!(
        received.first().map(|c| c["channel"].clone()),
        Some(json!("nightly"))
    );
    let (result, _, _) = run_with(&check, false, |out, _input, binding| {
        send(out, &hello_frame(binding));
        send(
            out,
            &frame(binding, 1, json!({"kind":"error","code":"network"})),
        );
        1
    });
    assert_eq!(
        result.err().map(|e| e.reason),
        Some(Failure::Remote(RemoteError::Network))
    );
}

#[test]
fn install_without_an_authoriser_is_unavailable_and_stops_the_helper() {
    let aborted = Arc::new(AtomicBool::new(false));
    let pipe = HelperPipe {
        identity: identity(),
        input: Box::new(std::io::sink()),
        output: Box::new(std::io::empty()),
        process: Box::new(FakeProcess(
            Arc::new(AtomicI32::new(i32::MIN)),
            aborted.clone(),
        )),
    };
    let command = install();
    let result = run(pipe, &command, &IDS, Options::for_command(&command.command));
    assert_eq!(result.err().map(|e| e.reason), Some(Failure::Unavailable));
    assert!(aborted.load(Ordering::SeqCst));
}

#[test]
fn the_reservation_is_released_only_before_the_handoff() {
    let temp = tempfile::tempdir().unwrap_or_else(|_| unreachable!());
    let home = temp.path();
    let reserved = pacer_admission::reserve(home, "tx-1", &[]).map(|r| r.reserved);
    assert_eq!(reserved.ok(), Some(true));
    let uncertain = AdapterError {
        reason: Failure::Closed,
        handoff: Handoff::Uncertain,
        rejection: None,
        before_frames: false,
    };
    assert_eq!(
        release_before_handoff(home, "tx-1", false, &uncertain).ok(),
        Some(false)
    );
    assert_eq!(
        pacer_admission::has_reservation(home, "tx-1").ok(),
        Some(true)
    );
    let none = AdapterError {
        handoff: Handoff::None,
        ..uncertain
    };
    assert_eq!(
        release_before_handoff(home, "tx-1", true, &none).ok(),
        Some(false)
    );
    assert_eq!(
        pacer_admission::has_reservation(home, "tx-1").ok(),
        Some(true)
    );
    assert_eq!(
        release_before_handoff(home, "tx-1", false, &none).ok(),
        Some(true)
    );
    assert_eq!(
        pacer_admission::has_reservation(home, "tx-1").ok(),
        Some(false)
    );
}

/// Records the moment the pipe declared the hand-off uncertain (review R1).
struct HandoffProcess {
    exit: Arc<AtomicI32>,
    handed: Arc<AtomicBool>,
}
impl HelperProcess for HandoffProcess {
    fn try_exit(&mut self) -> std::io::Result<Option<i32>> {
        let code = self.exit.load(Ordering::SeqCst);
        Ok((code != i32::MIN).then_some(code))
    }
    fn abort(&mut self) {}
    fn handed_off(&mut self) {
        self.handed.store(true, Ordering::SeqCst);
    }
}

#[test]
fn the_process_is_marked_handed_off_before_the_authorisation_is_written() {
    let command = install();
    let (service_in, mut helper_in) = UnixStream::pair().unwrap_or_else(|_| unreachable!());
    let (mut helper_out, service_out) = UnixStream::pair().unwrap_or_else(|_| unreachable!());
    let exit = Arc::new(AtomicI32::new(i32::MIN));
    let handed = Arc::new(AtomicBool::new(false));
    let binding = command.binding.clone();
    let (code, seen) = (exit.clone(), handed.clone());
    let helper = std::thread::spawn(move || {
        let _ = helper_in.set_read_timeout(Some(Duration::from_secs(5)));
        let _ = frame::read_value(&mut helper_in);
        send(&mut helper_out, &hello_frame(&binding));
        send(&mut helper_out, &prepared(&binding, "prepared", 1));
        let continuation = read_continuation(&mut helper_in);
        // The flag must already be set when the authorisation bytes arrive.
        let marked = seen.load(Ordering::SeqCst);
        drop(helper_out);
        code.store(0, Ordering::SeqCst);
        (continuation.is_some(), marked)
    });
    let pipe = HelperPipe {
        identity: identity(),
        input: Box::new(service_in),
        output: Box::new(service_out),
        process: Box::new(HandoffProcess {
            exit,
            handed: handed.clone(),
        }),
    };
    let mut options = Options::for_command(&command.command);
    options.timeout = Duration::from_secs(5);
    let mut grant = |_: &Prepared| true;
    options.authorize = Some(&mut grant);
    let result = run(pipe, &command, &IDS, options);
    let (received, marked) = helper.join().unwrap_or((false, false));
    assert!(received && marked);
    assert_eq!(result.err().map(|e| e.handoff), Some(Handoff::Uncertain));

    // A recovery command is a hand-off from its first byte.
    let mut recover = install();
    recover.command = crate::adapter::Command::Recover;
    let (service_in, mut helper_in) = UnixStream::pair().unwrap_or_else(|_| unreachable!());
    let (helper_out, service_out) = UnixStream::pair().unwrap_or_else(|_| unreachable!());
    let exit = Arc::new(AtomicI32::new(i32::MIN));
    let handed = Arc::new(AtomicBool::new(false));
    let code = exit.clone();
    let helper = std::thread::spawn(move || {
        let _ = helper_in.set_read_timeout(Some(Duration::from_secs(5)));
        let _ = frame::read_value(&mut helper_in);
        drop(helper_out);
        code.store(1, Ordering::SeqCst);
    });
    let pipe = HelperPipe {
        identity: identity(),
        input: Box::new(service_in),
        output: Box::new(service_out),
        process: Box::new(HandoffProcess {
            exit,
            handed: handed.clone(),
        }),
    };
    let mut options = Options::for_command(&recover.command);
    options.timeout = Duration::from_secs(5);
    let result = run(pipe, &recover, &IDS, options);
    let _ = helper.join();
    assert!(handed.load(Ordering::SeqCst));
    assert_eq!(result.err().map(|e| e.handoff), Some(Handoff::Uncertain));
}
