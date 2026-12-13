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
    start_with(pins, authority, |config| {
        config.verify_service = Box::new(|| true);
    })
}

/// `tweak` sees the 2 s hello limit and the fail-closed `verify_service` of [`Config::new`].
fn start_with(
    pins: PathBuf,
    authority: Arc<dyn Authority>,
    tweak: impl FnOnce(&mut Config),
) -> Fixture {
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
    tweak(&mut config);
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

#[test]
fn a_default_config_refuses_every_hello_until_the_service_check_is_supplied() {
    let fixture = start_with(own_exe(), Arc::new(Deny), |_| {});
    for role in ["helper", "helper"] {
        let (mut stream, challenge) = connect(&fixture.path);
        let _ = frame::write_value(&mut stream, &hello(&challenge, role));
        assert!(closed(&mut stream));
    }
    assert!(fixture.handle.channel().sessions().is_empty());
    assert_eq!(
        *lock(&fixture.lines),
        ["pacer: native hello rejected: verifyService"]
    );
}

fn ten_second_hello(pins: PathBuf, authority: Arc<dyn Authority>) -> Fixture {
    start_with(pins, authority, |config| {
        config.verify_service = Box::new(|| true);
        config.hello_timeout = Duration::from_secs(10);
    })
}

#[test]
fn a_peer_trickling_its_hello_is_dropped_at_the_ten_second_deadline() {
    use std::io::Write;
    let fixture = ten_second_hello(own_exe(), Arc::new(Deny));
    let (stream, challenge) = connect(&fixture.path);
    assert_eq!(challenge["kind"], "challenge");
    let started = Instant::now();
    let mut writer = stream.try_clone().unwrap_or_else(|_| unreachable!());
    // Declares a 1,000-byte hello, then sends one byte every 400 ms: each read succeeds well
    // inside any per-read limit, so only an absolute deadline ends it.
    let _ = writer.write_all(&1000_u32.to_be_bytes());
    let mut reader = stream;
    let _ = reader.set_read_timeout(Some(Duration::from_millis(400)));
    let mut ended = None;
    while started.elapsed() < Duration::from_secs(20) {
        let mut byte = [0_u8; 1];
        match std::io::Read::read(&mut reader, &mut byte) {
            Ok(0) => {
                ended = Some(started.elapsed());
                break;
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {}
            Err(_) => {
                ended = Some(started.elapsed());
                break;
            }
        }
        if writer.write_all(b" ").is_err() {
            ended = Some(started.elapsed());
            break;
        }
    }
    let ended = ended.unwrap_or_default();
    assert!(
        ended >= Duration::from_millis(9500) && ended < Duration::from_millis(11_500),
        "closed after {ended:?}"
    );
    assert!(fixture.handle.channel().sessions().is_empty());
}

#[test]
fn the_ninth_peer_is_refused_until_a_slot_frees() {
    let fixture = ten_second_hello(own_exe(), Arc::new(Deny));
    let mut peers: Vec<UnixStream> = (0..8)
        .map(|_| {
            let (stream, challenge) = connect(&fixture.path);
            assert_eq!(challenge["kind"], "challenge");
            stream
        })
        .collect();
    let (mut ninth, challenge) = connect(&fixture.path);
    assert_eq!(challenge, Value::Null, "the ninth peer got {challenge}");
    assert!(closed(&mut ninth));
    drop(peers.pop());
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut admitted = false;
    while Instant::now() < deadline && !admitted {
        let (_stream, challenge) = connect(&fixture.path);
        admitted = challenge["kind"] == "challenge";
        if !admitted {
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    assert!(admitted, "no slot after a peer left");
}

/// Sends each desktop the effect in turn and records whether it was acknowledged.
struct Recorder(Arc<Mutex<Vec<bool>>>);
impl Authority for Recorder {
    fn admit_desktop(&self, _: &VerifiedPeer, _: &Hello) -> Result<DesktopAdmission, Refusal> {
        Ok(DesktopAdmission::default())
    }
    fn handle(&self, _: &Session, request: &Request, channel: &Channel) -> Result<Reply, Refusal> {
        let binding = request.binding.as_ref().ok_or(Refusal("binding"))?;
        for desktop in channel
            .sessions()
            .iter()
            .filter(|s| s.role == Role::Desktop)
        {
            let acked = channel.effect(desktop.connection, "maintenance", Some(binding));
            lock(&self.0).push(acked.is_ok());
        }
        Ok(Reply::Frame(control::ack(&request.kind, binding)))
    }
}

fn register(path: &Path, role: &str) -> (UnixStream, Value) {
    let (mut stream, challenge) = connect(path);
    let _ = frame::write_value(&mut stream, &hello(&challenge, role));
    let registered = frame::read_value(&mut stream)
        .ok()
        .flatten()
        .unwrap_or(Value::Null);
    (stream, registered["sessionId"].clone())
}

#[test]
fn an_effect_ack_from_another_connection_neither_settles_nor_cancels_the_effect() {
    let results = Arc::new(Mutex::new(Vec::new()));
    let fixture = start(own_exe(), Arc::new(Recorder(results.clone())));
    let mut desktops = [
        register(&fixture.path, "desktop"),
        register(&fixture.path, "desktop"),
    ];
    let (mut helper, session) = register(&fixture.path, "helper");
    let binding = json!({"schema":1,"commandId":"c","installationId":"inst","transactionId":"tx","revision":1,"nonce":"a".repeat(64)});
    let _ = frame::write_value(
        &mut helper,
        &json!({"schema":1,"kind":"suppress-lifecycle","sessionId":session,"sequence":1,"binding":binding,"expected":null}),
    );
    // Find which desktop the first effect went to.
    let mut target = None;
    for _ in 0..40 {
        for (index, (stream, _)) in desktops.iter_mut().enumerate() {
            let _ = stream.set_read_timeout(Some(Duration::from_millis(50)));
            if let Ok(Some(effect)) = frame::read_value(stream) {
                target = Some((index, effect["effectId"].clone()));
            }
        }
        if target.is_some() {
            break;
        }
    }
    let Some((index, effect_id)) = target else {
        unreachable!("no desktop received the effect")
    };
    let ack = |session: &Value| json!({"schema":1,"kind":"effect-ack","sessionId":session,"sequence":1,"effectId":effect_id});
    // The other desktop acknowledges an effect that is not its own: it is closed.
    let (other, other_session) = &mut desktops[1 - index];
    let _ = other.set_read_timeout(Some(Duration::from_secs(5)));
    let _ = frame::write_value(other, &ack(other_session));
    assert!(closed(other));
    // The real target still settles it.
    let (own, own_session) = &mut desktops[index];
    let _ = frame::write_value(own, &ack(own_session));
    let _ = helper.set_read_timeout(Some(Duration::from_secs(15)));
    let reply = frame::read_value(&mut helper)
        .ok()
        .flatten()
        .unwrap_or(Value::Null);
    assert_eq!(reply["kind"], "ack");
    assert_eq!(lock(&results).first(), Some(&true));
}
