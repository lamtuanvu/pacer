#![allow(clippy::unwrap_used)]
use super::*;
use tokio::net::UnixListener;

#[tokio::test]
async fn a_legacy_session_controller_refuses_without_receiving_any_input() {
    let tmp = tempfile::tempdir().unwrap();
    let socket = tmp.path().join("session.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let host = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        async fn frame(stream: &mut UnixStream) -> u8 {
            let kind = stream.read_u8().await.unwrap();
            let size = stream.read_u32().await.unwrap();
            assert!(size < 4096);
            let mut data = vec![0; size as usize];
            stream.read_exact(&mut data).await.unwrap();
            kind
        }
        assert_eq!(frame(&mut stream).await, 1);
        send(
            &mut stream,
            5,
            br#"{"versions":[1,1],"controller":"cli:human","you":false}"#,
        )
        .await
        .unwrap();
        assert_eq!(frame(&mut stream).await, 8);
        send(
            &mut stream,
            5,
            br#"{"controller":"cli:human","reason":"refused","you":false}"#,
        )
        .await
        .unwrap();
        let mut byte = [0];
        assert_eq!(
            stream.read(&mut byte).await.unwrap(),
            0,
            "refused input must never reach the host"
        );
    });
    let ctx = Ctx::with(
        tmp.path().join("home"),
        tmp.path().join("pacer"),
        Default::default(),
        100.0,
    );
    let task = json!({"id":"t-20261214-160000-abcd","run":{"dir":tmp.path()}});
    assert_eq!(
        type_input(&ctx, &task, "must not type")
            .await
            .unwrap_err()
            .code,
        Code::Conflict
    );
    host.await.unwrap();
}

const CONTENDED_ID: &str = "t-20261110-000000-cafe";
const NOW: f64 = 1_000_000.0;

/// A running interactive task under `home` whose lane `operator-a` drove 5 s ago, and the
/// wrapper process its run directory names.
fn contended_task(home: &std::path::Path) -> (Ctx, std::process::Child) {
    let run = home.join("run");
    std::fs::create_dir_all(&run).unwrap();
    std::fs::write(run.join("run.sh"), "sleep 300\n").unwrap();
    std::fs::write(run.join("interactive.json"), "{}").unwrap();
    let wrapper = std::process::Command::new("sh")
        .arg(run.join("run.sh"))
        .spawn()
        .unwrap();
    std::fs::write(run.join("pid"), wrapper.id().to_string()).unwrap();
    let ctx = Ctx::with(
        home.join("home"),
        home.join("pacer"),
        Default::default(),
        NOW,
    );
    let task = json!({
        "id": CONTENDED_ID, "rev": 3, "state": "running", "createdAt": NOW - 100.0,
        "brief": {"goal": "g", "repo": "/tmp/repo"}, "attempts": [],
        "run": {"dir": run},
        "driving": {"by": "operator-a", "at": NOW - 5.0},
    });
    TaskStore::open(&ctx.pacer_home)
        .unwrap()
        .insert(&task, NOW - 100.0)
        .unwrap();
    (ctx, wrapper)
}

fn request(force: bool) -> Value {
    json!({"kind":"send","id":CONTENDED_ID,"text":"hi","force":force,"by":"operator-b"})
}

#[tokio::test]
async fn another_callers_recent_message_refuses_a_send_without_force() {
    let tmp = tempfile::tempdir().unwrap();
    let (ctx, mut wrapper) = contended_task(tmp.path());
    let error = NativeBridge { ctx: ctx.clone() }
        .call(request(false))
        .await
        .unwrap_err();
    assert_eq!(error.code, Code::Conflict);
    assert_eq!(
        error.message,
        "operator-a sent a message 5s ago; use --force to send anyway"
    );
    // Refused: the lane still belongs to the first caller and nothing was typed.
    let stored = TaskStore::open(&ctx.pacer_home)
        .unwrap()
        .read(CONTENDED_ID)
        .unwrap()
        .unwrap();
    assert_eq!(stored["driving"]["by"], "operator-a");
    wrapper.kill().unwrap();
    wrapper.wait().unwrap();
}

#[tokio::test]
async fn force_takes_the_lane_from_another_caller_and_delivers() {
    let tmp = tempfile::tempdir().unwrap();
    let (ctx, mut wrapper) = contended_task(tmp.path());
    let socket = tmp.path().join("run/session.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let host = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut kinds = Vec::new();
        loop {
            let kind = stream.read_u8().await.unwrap();
            let size = stream.read_u32().await.unwrap();
            let mut data = vec![0; size as usize];
            stream.read_exact(&mut data).await.unwrap();
            kinds.push(kind);
            match kind {
                1 => send(&mut stream, 5, br#"{"versions":[1,1]}"#)
                    .await
                    .unwrap(),
                8 => send(&mut stream, 5, br#"{"controller":"cli","you":true}"#)
                    .await
                    .unwrap(),
                9 => {
                    send(&mut stream, 5, br#"{"you":false}"#).await.unwrap();
                    return kinds;
                }
                _ => {}
            }
        }
    });
    let updated = NativeBridge { ctx: ctx.clone() }
        .call(request(true))
        .await
        .unwrap();
    assert_eq!(updated["driving"]["by"], "operator-b");
    assert_eq!(host.await.unwrap(), [1, 8, 10, 10, 9]);
    wrapper.kill().unwrap();
    wrapper.wait().unwrap();
}
