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
