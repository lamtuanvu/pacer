use super::*;
use crate::peer::ProcessDetails;
use std::path::Path;

struct Pins(PathBuf);
impl CodeIdentity for Pins {
    fn check_static(&self, path: &Path, _role: Role) -> bool {
        path == self.0
    }
    fn check_process(
        &self,
        process: &ProcessDetails,
        _token: Option<&[u32; 8]>,
        _role: Role,
    ) -> bool {
        process.executable == self.0
    }
}

fn own_exe() -> PathBuf {
    std::env::current_exe()
        .and_then(|p| p.canonicalize())
        .unwrap_or_default()
}

struct Fixture {
    handle: ChannelHandle,
    path: PathBuf,
    lines: Arc<Mutex<Vec<String>>>,
    _temp: tempfile::TempDir,
}

fn start(pins: PathBuf, authority: Arc<dyn Authority>) -> Fixture {
    let temp = tempfile::tempdir().unwrap_or_else(|_| unreachable!());
    let path = temp.path().join("c.sock");
    let listener = UnixListener::bind(&path).unwrap_or_else(|_| unreachable!());
    let lines = Arc::new(Mutex::new(Vec::new()));
    let sink = lines.clone();
    let mut config = Config::new(
        7433,
        ProcessIdentity::own().unwrap_or_else(|| unreachable!()),
        "1.2.3",
    );
    config.log = Box::new(move |line| lock(&sink).push(line.to_owned()));
    config.hello_timeout = Duration::from_secs(2);
    let handle = Channel::start(listener, config, Arc::new(Pins(pins)), authority)
        .unwrap_or_else(|_| unreachable!());
    Fixture {
        handle,
        path,
        lines,
        _temp: temp,
    }
}

fn connect(path: &Path) -> (UnixStream, Value) {
    let mut stream = UnixStream::connect(path).unwrap_or_else(|_| unreachable!());
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let challenge = frame::read_value(&mut stream)
        .ok()
        .flatten()
        .unwrap_or(Value::Null);
    (stream, challenge)
}

fn hello(challenge: &Value, role: &str) -> Value {
    json!({"schema":1,"kind":"hello","nonce":"b".repeat(64),"challenge":challenge["nonce"],"version":"1.0.0","role":role})
}

fn closed(stream: &mut UnixStream) -> bool {
    matches!(frame::read_value(stream), Ok(None) | Err(_))
}

#[test]
fn a_helper_registers_and_heartbeats_with_ordered_sequences() {
    let fixture = start(own_exe(), Arc::new(Deny));
    let (mut stream, challenge) = connect(&fixture.path);
    assert_eq!(challenge["kind"], "challenge");
    assert_eq!(challenge["port"], 7433);
    assert_eq!(challenge["service"]["pid"], std::process::id());
    assert!(frame::write_value(&mut stream, &hello(&challenge, "helper")).is_ok());
    let registered = frame::read_value(&mut stream)
        .ok()
        .flatten()
        .unwrap_or(Value::Null);
    assert_eq!(registered["kind"], "registered");
    assert_eq!(registered["nonce"], "b".repeat(64));
    assert_eq!(registered["installation"], Value::Null);
    let session = registered["sessionId"].clone();
    assert_eq!(fixture.handle.channel().sessions().len(), 1);
    let beat = |sequence: u64| json!({"schema":1,"kind":"heartbeat","sessionId":session,"sequence":sequence});
    assert!(frame::write_value(&mut stream, &beat(1)).is_ok());
    let alive = frame::read_value(&mut stream)
        .ok()
        .flatten()
        .unwrap_or(Value::Null);
    assert_eq!(alive, json!({"schema":1,"kind":"alive","sequence":1}));
    // A replayed sequence closes the session.
    assert!(frame::write_value(&mut stream, &beat(1)).is_ok());
    assert!(closed(&mut stream));
    assert!(lock(&fixture.lines).is_empty());
}

#[test]
fn the_default_authority_refuses_helper_requests_and_desktops() {
    let fixture = start(own_exe(), Arc::new(Deny));
    let (mut stream, challenge) = connect(&fixture.path);
    let _ = frame::write_value(&mut stream, &hello(&challenge, "helper"));
    let registered = frame::read_value(&mut stream)
        .ok()
        .flatten()
        .unwrap_or(Value::Null);
    let request = json!({"schema":1,"kind":"helper-context","sessionId":registered["sessionId"],"sequence":1,
        "binding":{"schema":1,"commandId":"c","installationId":"i","transactionId":null,"revision":1,"nonce":"a".repeat(64)}});
    let _ = frame::write_value(&mut stream, &request);
    assert!(closed(&mut stream));
    let (mut desktop, challenge) = connect(&fixture.path);
    let _ = frame::write_value(&mut desktop, &hello(&challenge, "desktop"));
    assert!(closed(&mut desktop));
    assert_eq!(
        *lock(&fixture.lines),
        ["pacer: native hello rejected: desktop sessions unavailable"]
    );
}

#[test]
fn refused_hellos_are_logged_once_per_reason_per_five_minutes() {
    let fixture = start(PathBuf::from("/usr/bin/true"), Arc::new(Deny));
    for _ in 0..3 {
        let (mut stream, challenge) = connect(&fixture.path);
        let _ = frame::write_value(&mut stream, &hello(&challenge, "helper"));
        assert!(closed(&mut stream));
    }
    let (mut stream, _) = connect(&fixture.path);
    let _ = frame::write_value(
        &mut stream,
        &hello(&json!({"nonce":"f".repeat(64)}), "helper"),
    );
    assert!(closed(&mut stream));
    let (mut stream, _) = connect(&fixture.path);
    let _ = frame::write_value(&mut stream, &json!({"schema":1,"kind":"hello"}));
    assert!(closed(&mut stream));
    assert_eq!(
        *lock(&fixture.lines),
        [
            "pacer: native hello rejected: verifyPeer: code requirement",
            "pacer: native hello rejected: challenge mismatch",
            "pacer: native hello rejected: helloSchema",
        ]
    );
    let channel = fixture.handle.channel();
    let later = Instant::now() + Duration::from_secs(301);
    assert!(channel.log_hello_refusal("challenge mismatch", later));
    assert!(!channel.log_hello_refusal("challenge mismatch", later + Duration::from_secs(1)));
}

#[test]
fn an_oversized_or_silent_peer_is_closed_without_a_session() {
    let fixture = start(own_exe(), Arc::new(Deny));
    let (mut stream, _) = connect(&fixture.path);
    use std::io::Write;
    let _ = stream.write_all(&u32::MAX.to_be_bytes());
    assert!(closed(&mut stream));
    let (mut silent, _) = connect(&fixture.path);
    let started = Instant::now();
    assert!(closed(&mut silent));
    assert!(started.elapsed() >= Duration::from_millis(1500));
    assert!(fixture.handle.channel().sessions().is_empty());
    assert!(lock(&fixture.lines).is_empty());
}

struct Context;
impl Authority for Context {
    fn admit_desktop(
        &self,
        _peer: &VerifiedPeer,
        _hello: &Hello,
    ) -> Result<DesktopAdmission, Refusal> {
        Ok(DesktopAdmission {
            session_id: Some("desktop-1".into()),
            installation: Some(json!({"id":"inst"})),
        })
    }
    fn handle(
        &self,
        session: &Session,
        request: &Request,
        channel: &Channel,
    ) -> Result<Reply, Refusal> {
        match request.kind.as_str() {
            "helper-context" => Ok(Reply::Frame(
                json!({"schema":1,"binding":request.binding,"role":session.role}),
            )),
            "suppress-lifecycle" => {
                let binding = request.binding.as_ref().ok_or(Refusal("binding"))?;
                for desktop in channel
                    .sessions()
                    .iter()
                    .filter(|s| s.role == Role::Desktop)
                {
                    channel.effect(desktop.connection, "maintenance", Some(binding))?;
                }
                Ok(Reply::Frame(control::ack(&request.kind, binding)))
            }
            _ => Err(Refusal("request unavailable")),
        }
    }
}

#[test]
fn an_authority_answers_and_effects_reach_desktops_through_their_ack() {
    let fixture = start(own_exe(), Arc::new(Context));
    let (mut desktop, challenge) = connect(&fixture.path);
    let _ = frame::write_value(&mut desktop, &hello(&challenge, "desktop"));
    let registered = frame::read_value(&mut desktop)
        .ok()
        .flatten()
        .unwrap_or(Value::Null);
    assert_eq!(registered["sessionId"], "desktop-1");
    assert_eq!(registered["installation"]["id"], "inst");
    let (mut helper, challenge) = connect(&fixture.path);
    let _ = frame::write_value(&mut helper, &hello(&challenge, "helper"));
    let session = frame::read_value(&mut helper)
        .ok()
        .flatten()
        .unwrap_or(Value::Null)["sessionId"]
        .clone();
    let binding = json!({"schema":1,"commandId":"c","installationId":"inst","transactionId":"tx","revision":1,"nonce":"a".repeat(64)});
    let _ = frame::write_value(
        &mut helper,
        &json!({"schema":1,"kind":"helper-context","sessionId":session,"sequence":1,"binding":binding}),
    );
    let context = frame::read_value(&mut helper)
        .ok()
        .flatten()
        .unwrap_or(Value::Null);
    assert_eq!(context["binding"], binding);
    let suppress = json!({"schema":1,"kind":"suppress-lifecycle","sessionId":session,"sequence":2,"binding":binding,"expected":null});
    let _ = frame::write_value(&mut helper, &suppress);
    let effect = frame::read_value(&mut desktop)
        .ok()
        .flatten()
        .unwrap_or(Value::Null);
    assert_eq!(effect["kind"], "maintenance");
    assert_eq!(effect["binding"], binding);
    let ack = json!({"schema":1,"kind":"effect-ack","sessionId":"desktop-1","sequence":1,"effectId":effect["effectId"]});
    let _ = frame::write_value(&mut desktop, &ack);
    let reply = frame::read_value(&mut helper)
        .ok()
        .flatten()
        .unwrap_or(Value::Null);
    assert_eq!(
        reply,
        json!({"schema":1,"kind":"ack","action":"suppress-lifecycle","binding":binding})
    );
    // A desktop may not send helper requests.
    let wrong = json!({"schema":1,"kind":"helper-context","sessionId":"desktop-1","sequence":2,"binding":binding});
    let _ = frame::write_value(&mut desktop, &wrong);
    assert!(closed(&mut desktop));
}
