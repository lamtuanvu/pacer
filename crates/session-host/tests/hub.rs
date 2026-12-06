#![allow(clippy::unwrap_used, clippy::expect_used)]

use pacer_session_host::hub::{
    DeliveryTiming, END_FLUSH_TIMEOUT_MS, HostProtocol, Hub, HubHandlers, MAX_INBOUND_FRAME,
    frame_type,
};
use pacer_sessions::framing::{Frame, WireDecoder, wire};
use serde_json::{Value, json};
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream, duplex};

struct TestViewer {
    stream: DuplexStream,
    decoder: WireDecoder,
}

impl TestViewer {
    async fn send(&mut self, kind: u8, body: &Value) {
        let packet = wire(kind, serde_json::to_string(body).unwrap().as_bytes()).unwrap();
        self.stream.write_all(&packet).await.unwrap();
        self.stream.flush().await.unwrap();
    }

    async fn send_bytes(&mut self, kind: u8, bytes: &[u8]) {
        let packet = wire(kind, bytes).unwrap();
        self.stream.write_all(&packet).await.unwrap();
        self.stream.flush().await.unwrap();
    }

    async fn read_frames(&mut self, count: usize) -> Vec<Frame> {
        let mut out = Vec::new();
        let mut buf = vec![0u8; 65536];
        while out.len() < count {
            let n = self.stream.read(&mut buf).await.unwrap();
            if n == 0 {
                break;
            }
            out.extend(self.decoder.push(&buf[..n]).unwrap());
        }
        out
    }

    async fn read_until_eof(&mut self) -> (Vec<Frame>, usize) {
        let mut out = Vec::new();
        let mut max_chunk = 0usize;
        let mut buf = vec![0u8; 131072];
        loop {
            let n = self.stream.read(&mut buf).await.unwrap();
            if n == 0 {
                break;
            }
            max_chunk = max_chunk.max(n);
            out.extend(self.decoder.push(&buf[..n]).unwrap());
        }
        (out, max_chunk)
    }

    async fn try_drain_frames(&mut self) -> (Vec<Frame>, bool) {
        let mut out = Vec::new();
        let mut buf = vec![0u8; 65536];
        let mut eof = false;
        loop {
            tokio::select! {
                biased;
                res = self.stream.read(&mut buf) => match res {
                    Ok(0) | Err(_) => {
                        eof = true;
                        break;
                    }
                    Ok(n) => out.extend(self.decoder.push(&buf[..n]).unwrap()),
                },
                _ = std::future::ready(()) => break,
            }
        }
        (out, eof)
    }
}

fn connect(hub: &Hub, buf_size: usize) -> TestViewer {
    let (client, server) = duplex(buf_size);
    hub.add(server);
    TestViewer {
        stream: client,
        decoder: WireDecoder::default(),
    }
}

fn json_body(frame: &Frame) -> Value {
    serde_json::from_slice(&frame.data).unwrap()
}

fn basic_hub() -> Hub {
    Hub::new(
        None,
        DeliveryTiming::default(),
        false,
        HubHandlers {
            snapshot: Box::new(|| wire(frame_type::SNAPSHOT, br#"{"outputOffset":4}"#).unwrap()),
            since: Box::new(|from| (from == 2).then(|| vec![b"ab".to_vec()])),
            ..Default::default()
        },
    )
}

#[derive(Default)]
struct SharedEvents {
    inputs: Vec<(Vec<u8>, bool)>,
    sizes: Vec<(u16, u16)>,
    markers: Vec<(String, String)>,
    released: Vec<String>,
    states: Vec<(usize, Option<String>, Option<String>)>,
}

fn shared_hub(timing: DeliveryTiming, refuse_deliver: bool) -> (Hub, Arc<Mutex<SharedEvents>>) {
    let log = Arc::new(Mutex::new(SharedEvents::default()));
    let l1 = Arc::clone(&log);
    let l2 = Arc::clone(&log);
    let l3 = Arc::clone(&log);
    let l4 = Arc::clone(&log);
    let l5 = Arc::new(Mutex::new(()));
    let _ = l5;
    let l_rel = Arc::clone(&log);
    let hub = Hub::new(
        Some(HostProtocol {
            pacer: "0.0.0".into(),
            versions: [1, 2],
        }),
        timing,
        refuse_deliver,
        HubHandlers {
            snapshot: Box::new(|| wire(frame_type::SNAPSHOT, b"{}").unwrap()),
            input: Box::new(move |bytes, delivery| {
                l1.lock().unwrap().inputs.push((bytes.to_vec(), delivery));
            }),
            resize: Box::new(move |cols, rows| {
                l2.lock().unwrap().sizes.push((cols, rows));
            }),
            marker: Box::new(move |kind, label| {
                l3.lock().unwrap().markers.push((kind.into(), label.into()));
            }),
            changed: Box::new(move |viewers, controller, active| {
                l4.lock().unwrap().states.push((
                    viewers,
                    controller.map(str::to_owned),
                    active.map(str::to_owned),
                ));
            }),
            release: Box::new(move |label| {
                l_rel.lock().unwrap().released.push(label.into());
            }),
            ..Default::default()
        },
    );
    (hub, log)
}

#[tokio::test]
async fn sixteen_viewers_join_17th_refused_and_disconnect_frees_capacity() {
    let hub = basic_hub();
    let mut peers = Vec::new();
    for i in 0..16 {
        let mut p = connect(&hub, 65536);
        p.send(
            frame_type::HELLO,
            &json!({"v": 1, "label": format!("v{i}")}),
        )
        .await;
        let frames = p.read_frames(2).await;
        assert_eq!(frames[0].type_kind(), frame_type::SNAPSHOT);
        assert_eq!(frames[1].type_kind(), frame_type::CONTROL);
        peers.push(p);
    }
    assert_eq!(hub.size(), 16);

    let mut rejected = connect(&hub, 65536);
    rejected.send(frame_type::HELLO, &json!({"v": 1})).await;
    let (frames, _) = rejected.read_until_eof().await;
    assert_eq!(frames.len(), 1);
    assert_eq!(frames[0].kind, frame_type::EXIT);
    assert!(
        json_body(&frames[0])["reason"]
            .as_str()
            .unwrap()
            .contains("16 viewers")
    );

    drop(peers.remove(0));
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert_eq!(hub.size(), 15);
    hub.destroy();
}

#[tokio::test]
async fn resume_output_control_and_takeover_release() {
    let released = Arc::new(Mutex::new(Vec::<String>::new()));
    let r1 = Arc::clone(&released);
    let hub = Hub::new(
        None,
        DeliveryTiming::default(),
        false,
        HubHandlers {
            snapshot: Box::new(|| wire(frame_type::SNAPSHOT, br#"{"outputOffset":4}"#).unwrap()),
            since: Box::new(|from| (from == 2).then(|| vec![b"ab".to_vec()])),
            release: Box::new(move |label| r1.lock().unwrap().push(label.into())),
            ..Default::default()
        },
    );

    let mut a = connect(&hub, 65536);
    a.send(
        frame_type::HELLO,
        &json!({"v": 1, "from": 2, "label": "watcher"}),
    )
    .await;
    let init = a.read_frames(2).await;
    assert_eq!(init[0].kind, frame_type::OUTPUT);
    assert_eq!(init[0].data, b"ab");
    assert_eq!(init[1].kind, frame_type::CONTROL);

    hub.broadcast(wire(frame_type::OUTPUT, b"c").unwrap());
    let f = a.read_frames(1).await;
    assert_eq!(f[0].kind, frame_type::OUTPUT);
    assert_eq!(f[0].data, b"c");

    a.send(frame_type::TAKE, &json!({})).await;
    let ctrl = a.read_frames(1).await;
    assert_eq!(ctrl[0].kind, frame_type::CONTROL);
    assert_eq!(hub.controller().as_deref(), Some("cli:watcher"));

    a.send(frame_type::RELEASE, &json!({})).await;
    let rel = a.read_frames(1).await;
    assert_eq!(json_body(&rel[0])["reason"], "released");
    assert_eq!(*released.lock().unwrap(), vec!["cli:watcher"]);
}

#[tokio::test]
async fn oversized_or_backpressured_viewer_resyncs_and_large_snapshot_slices() {
    let big = wire(
        frame_type::SNAPSHOT,
        serde_json::to_string(&json!({"screenAnsi": "x".repeat(2 * 1024 * 1024)}))
            .unwrap()
            .as_bytes(),
    )
    .unwrap();
    let hub_slice = Hub::new(
        None,
        DeliveryTiming::default(),
        false,
        HubHandlers {
            snapshot: Box::new(move || big.clone()),
            ..Default::default()
        },
    );
    let mut big_viewer = connect(&hub_slice, 65536);
    big_viewer.send(frame_type::HELLO, &json!({"v": 1})).await;
    let mut snapshot_buf = Vec::new();
    let mut decoder = WireDecoder::default();
    let mut decoded = Vec::new();
    let mut chunk = vec![0u8; 131072];
    while decoded.len() < 2 {
        let n = big_viewer.stream.read(&mut chunk).await.unwrap();
        assert!(n <= 65536, "chunk exceeded 64 KiB: {n}");
        snapshot_buf.extend_from_slice(&chunk[..n]);
        decoded.extend(decoder.push(&chunk[..n]).unwrap());
    }
    assert_eq!(
        decoded.iter().map(|f| f.kind).collect::<Vec<_>>(),
        vec![frame_type::SNAPSHOT, frame_type::CONTROL]
    );
    drop(hub_slice);

    let hub = basic_hub();
    let mut slow = connect(&hub, 1024);
    let mut fast = connect(&hub, 2 * 1024 * 1024);
    slow.send(frame_type::HELLO, &json!({"v": 1})).await;
    fast.send(frame_type::HELLO, &json!({"v": 1})).await;
    let _ = slow.read_frames(2).await;
    let _ = fast.read_frames(2).await;

    for _ in 0..18 {
        hub.broadcast(wire(frame_type::OUTPUT, &vec![b'a'; 65536]).unwrap());
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    let fast_frames = fast.read_frames(18).await;
    assert!(fast_frames.iter().all(|f| f.kind == frame_type::OUTPUT));

    tokio::time::sleep(Duration::from_millis(30)).await;
    let mut slow_frames = Vec::new();
    let mut buf = vec![0u8; 65536];
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while tokio::time::Instant::now() < deadline {
        let res =
            tokio::time::timeout(Duration::from_millis(100), slow.stream.read(&mut buf)).await;
        match res {
            Ok(Ok(0)) | Err(_) => break,
            Ok(Ok(n)) => slow_frames.extend(slow.decoder.push(&buf[..n]).unwrap()),
            Ok(Err(_)) => break,
        }
    }
    let kinds: Vec<u8> = slow_frames.iter().map(|f| f.kind).collect();
    let tail = &kinds[kinds.len().saturating_sub(3)..];
    assert_eq!(
        tail,
        &[
            frame_type::RESYNC,
            frame_type::SNAPSHOT,
            frame_type::CONTROL
        ],
        "got kinds {kinds:?}"
    );

    let mut single = connect(&hub, 2 * 1024 * 1024);
    single.send(frame_type::HELLO, &json!({"v": 1})).await;
    let _ = single.read_frames(2).await;
    hub.broadcast(wire(frame_type::OUTPUT, &vec![b'b'; 1024 * 1024]).unwrap());
    let resynced = single.read_frames(3).await;
    assert_eq!(
        resynced.iter().map(|f| f.kind).collect::<Vec<_>>(),
        vec![
            frame_type::RESYNC,
            frame_type::SNAPSHOT,
            frame_type::CONTROL,
        ]
    );
    hub.broadcast(wire(frame_type::OUTPUT, b"next").unwrap());
    let next = single.read_frames(1).await;
    assert_eq!(next[0].kind, frame_type::OUTPUT);
    assert_eq!(next[0].data, b"next");
    assert_eq!(
        resynced.iter().map(|f| f.kind).collect::<Vec<_>>(),
        vec![
            frame_type::RESYNC,
            frame_type::SNAPSHOT,
            frame_type::CONTROL
        ]
    );
}

#[tokio::test]
async fn end_flushes_pending_frames_and_rounds_exit_timestamp() {
    let hub = basic_hub();
    let mut p = connect(&hub, 65536);
    p.send(frame_type::HELLO, &json!({"v": 1})).await;
    let _ = p.read_frames(2).await;

    hub.broadcast(wire(frame_type::OUTPUT, b"first").unwrap());
    hub.broadcast(wire(frame_type::OUTPUT, b"last").unwrap());
    hub.end(143, Some(1762876932.4)).await;

    let (frames, _) = p.read_until_eof().await;
    assert_eq!(
        frames.iter().map(|f| f.kind).collect::<Vec<_>>(),
        vec![frame_type::OUTPUT, frame_type::OUTPUT, frame_type::EXIT]
    );
    assert_eq!(
        json_body(&frames[2]),
        json!({"code": 143, "at": 1762876932})
    );

    let hub2 = basic_hub();
    let mut q = connect(&hub2, 65536);
    q.send(frame_type::HELLO, &json!({"v": 1})).await;
    let _ = q.read_frames(2).await;
    hub2.end(143, None).await;
    let (frames2, _) = q.read_until_eof().await;
    assert_eq!(json_body(frames2.last().unwrap()), json!({"code": 143}));

    let hub3 = basic_hub();
    let mut holder = connect(&hub3, 65536);
    holder
        .send(frame_type::HELLO, &json!({"v": 1, "label": "lead"}))
        .await;
    let _ = holder.read_frames(2).await;
    holder.send(frame_type::TAKE, &json!({})).await;
    let _ = holder.read_frames(1).await;
    hub3.end(0, Some(100.6)).await;
    let (frames3, _) = holder.read_until_eof().await;
    assert_eq!(
        frames3.iter().map(|f| f.kind).collect::<Vec<_>>(),
        vec![frame_type::CONTROL, frame_type::EXIT]
    );
    assert_eq!(json_body(&frames3[0])["reason"], "ended");
    assert_eq!(json_body(&frames3[1]), json!({"code": 0, "at": 101}));
}

#[tokio::test(start_paused = true)]
async fn hello_timeout_and_cursor_report_window_use_tokio_clock() {
    let (hub, events) = shared_hub(DeliveryTiming::default(), false);
    let mut slow_hello = connect(&hub, 65536);
    tokio::time::advance(Duration::from_millis(5005)).await;
    let (eof, _) = slow_hello.read_until_eof().await;
    assert!(eof.is_empty());

    let mut a = connect(&hub, 65536);
    a.send(
        frame_type::HELLO,
        &json!({"v": 1, "label": "a", "versions": [1, 2]}),
    )
    .await;
    let _ = a.read_frames(2).await;

    a.send_bytes(frame_type::INPUT, b"\x1b[1;2R").await;
    tokio::time::sleep(Duration::from_millis(5)).await;
    hub.answered_cursor_report();
    a.send_bytes(frame_type::INPUT, b"\x1b[12;40R").await;
    a.send_bytes(frame_type::INPUT, b"\x1b[12;40Rz").await;
    tokio::time::sleep(Duration::from_millis(5)).await;
    tokio::time::advance(Duration::from_millis(2100)).await;
    a.send_bytes(frame_type::INPUT, b"\x1b[5;6R").await;
    tokio::time::sleep(Duration::from_millis(10)).await;

    let inputs: Vec<Vec<u8>> = events
        .lock()
        .unwrap()
        .inputs
        .iter()
        .map(|(b, _)| b.clone())
        .collect();
    assert_eq!(
        inputs,
        vec![b"\x1b[1;2R".to_vec(), b"z".to_vec(), b"\x1b[5;6R".to_vec()]
    );
}

#[tokio::test(start_paused = true)]
async fn shared_delivery_window_matches_adr_0023_timing_and_holding() {
    let fast = DeliveryTiming {
        quiet_ms: 40,
        window_ms: 120,
        timeout_ms: 250,
        max_window_ms: 220,
    };
    let (hub, events) = shared_hub(fast, false);
    let mut pacer = connect(&hub, 65536);
    let mut human = connect(&hub, 65536);
    pacer
        .send(
            frame_type::HELLO,
            &json!({"v": 1, "label": "pacer", "versions": [1, 2]}),
        )
        .await;
    human
        .send(
            frame_type::HELLO,
            &json!({"v": 1, "label": "human", "versions": [1, 2]}),
        )
        .await;
    let _ = pacer.read_frames(2).await;
    let _ = human.read_frames(2).await;

    human.send_bytes(frame_type::INPUT, b"done\r").await;
    pacer.send(frame_type::DELIVER, &json!({})).await;
    tokio::time::sleep(Duration::from_millis(10)).await;
    assert_eq!(hub.active().as_deref(), Some("cli:human"));

    tokio::time::advance(Duration::from_millis(50)).await;
    let pacer_granted = pacer.read_frames(2).await;
    assert!(pacer_granted.iter().any(|f| f.kind == frame_type::GRANTED));

    human.send_bytes(frame_type::INPUT, b"held").await;
    pacer.send_bytes(frame_type::INPUT, b"paste\r").await;
    pacer
        .send(frame_type::DELIVER, &json!({"done": true}))
        .await;
    tokio::time::sleep(Duration::from_millis(5)).await;

    let done = pacer.read_frames(1).await;
    assert_eq!(done[0].kind, frame_type::DELIVERED);
    assert_eq!(
        json_body(&done[0]),
        json!({"ok": true, "label": "cli:pacer"})
    );

    let human_frames = human.read_frames(2).await;
    assert_eq!(human_frames[0].kind, frame_type::CONTROL);
    assert_eq!(json_body(&human_frames[0])["active"], "cli:human");
    assert_eq!(human_frames[1].kind, frame_type::DELIVERED);
    assert_eq!(
        json_body(&human_frames[1]),
        json!({"ok": true, "label": "cli:pacer"})
    );

    let guard = events.lock().unwrap();
    assert_eq!(
        guard.inputs,
        vec![
            (b"done\r".to_vec(), false),
            (b"paste\r".to_vec(), true),
            (b"held".to_vec(), false),
        ]
    );
    assert_eq!(hub.active().as_deref(), Some("cli:human"));
}

#[tokio::test]
async fn raw_non_utf8_input_preserves_bytes_and_refuse_deliver_works() {
    let (hub, events) = shared_hub(DeliveryTiming::default(), true);
    let mut p = connect(&hub, 65536);
    p.send(
        frame_type::HELLO,
        &json!({"v": 1, "label": "bin", "versions": [1, 2]}),
    )
    .await;
    let _ = p.read_frames(2).await;

    p.send(frame_type::DELIVER, &json!({})).await;
    let refused = p.read_frames(1).await;
    assert_eq!(refused[0].kind, frame_type::DELIVERED);
    assert_eq!(json_body(&refused[0])["cause"], "refused");

    p.send_bytes(frame_type::INPUT, &[0xff, 0xfe, b'a']).await;
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert_eq!(
        events.lock().unwrap().inputs,
        vec![(vec![0xff, 0xfe, b'a'], false)]
    );
}

#[tokio::test(start_paused = true)]
async fn shared_read_only_expired_unused_max_window_and_focus_resize() {
    let fast = DeliveryTiming {
        quiet_ms: 20,
        window_ms: 60,
        timeout_ms: 200,
        max_window_ms: 150,
    };
    let (hub, events) = shared_hub(fast, false);

    let mut ro = connect(&hub, 65536);
    ro.send(
        frame_type::HELLO,
        &json!({"v": 1, "label": "ro", "readOnly": true, "versions": [1, 2]}),
    )
    .await;
    let _ = ro.read_frames(2).await;
    ro.send_bytes(frame_type::INPUT, b"nope").await;
    ro.send(frame_type::DELIVER, &json!({})).await;
    let ro_del = ro.read_frames(1).await;
    assert_eq!(json_body(&ro_del[0])["cause"], "read-only");

    let mut legacy = connect(&hub, 65536);
    legacy
        .send(frame_type::HELLO, &json!({"v": 1, "label": "old"}))
        .await;
    let _ = legacy.read_frames(2).await;
    legacy.send(frame_type::TAKE, &json!({})).await;
    let _ = legacy.read_frames(1).await;
    legacy
        .send(frame_type::SIZE, &json!({"cols": 90, "rows": 30}))
        .await;
    legacy.send(frame_type::RELEASE, &json!({})).await;
    let _ = legacy.read_frames(1).await;
    tokio::time::sleep(Duration::from_millis(5)).await;
    assert_eq!(events.lock().unwrap().released, vec!["cli:old"]);
    assert_eq!(events.lock().unwrap().sizes, vec![(90, 30)]);

    let mut agent = connect(&hub, 65536);
    agent
        .send(
            frame_type::HELLO,
            &json!({"v": 1, "label": "agent", "versions": [1, 2]}),
        )
        .await;
    let _ = agent.read_frames(2).await;
    agent
        .send(frame_type::SIZE, &json!({"cols": 120, "rows": 40}))
        .await;
    agent.send(frame_type::FOCUS, &json!({})).await;
    let active_ctrl = agent.read_frames(1).await;
    assert_eq!(active_ctrl[0].kind, frame_type::CONTROL);
    assert_eq!(json_body(&active_ctrl[0])["active"], "cli:agent");
    assert_eq!(events.lock().unwrap().sizes, vec![(90, 30), (120, 40)]);

    // Unused window expires after window_ms; late input is dropped until cancel.
    agent.send(frame_type::DELIVER, &json!({})).await;
    let granted = agent.read_frames(1).await;
    assert_eq!(granted[0].kind, frame_type::GRANTED);
    tokio::time::sleep(Duration::from_millis(70)).await;
    let expired_unused = agent.read_frames(1).await;
    assert_eq!(json_body(&expired_unused[0])["cause"], "expired-unused");

    agent.send_bytes(frame_type::INPUT, b"dropped").await;
    tokio::time::sleep(Duration::from_millis(5)).await;
    assert!(events.lock().unwrap().inputs.is_empty());

    agent
        .send(frame_type::DELIVER, &json!({"cancel": true}))
        .await;
    agent.send_bytes(frame_type::INPUT, b"ok\r").await;
    tokio::time::sleep(Duration::from_millis(5)).await;
    assert_eq!(
        events.lock().unwrap().inputs,
        vec![(b"ok\r".to_vec(), false)]
    );

    // Typing extends past window_ms up to max_window_ms.
    tokio::time::sleep(Duration::from_millis(30)).await;
    agent.send(frame_type::DELIVER, &json!({})).await;
    let _ = agent.read_frames(1).await;
    agent.send_bytes(frame_type::INPUT, b"half").await;
    tokio::time::sleep(Duration::from_millis(80)).await;
    tokio::time::sleep(Duration::from_millis(90)).await;
    let capped = agent.read_frames(1).await;
    assert_eq!(json_body(&capped[0])["cause"], "expired");

    // Invalid JSON on TAKE disconnects cleanly (drain the two earlier active updates first).
    let active_updates = ro.read_frames(2).await;
    assert!(active_updates.iter().all(|f| f.kind == frame_type::CONTROL));
    ro.send_bytes(frame_type::TAKE, b"not-json").await;
    let (eof, _) = ro.read_until_eof().await;
    assert!(eof.is_empty());
}

#[tokio::test(start_paused = true)]
async fn viewer_added_to_old_hub_gets_full_hello_window() {
    let (hub, _) = shared_hub(DeliveryTiming::default(), false);
    tokio::time::advance(Duration::from_millis(10_000)).await;

    let mut timely = connect(&hub, 65536);
    tokio::time::advance(Duration::from_millis(4_500)).await;
    for _ in 0..8 {
        tokio::task::yield_now().await;
    }
    timely
        .send(
            frame_type::HELLO,
            &json!({"v": 1, "label": "timely", "versions": [1, 2]}),
        )
        .await;
    let init = timely.read_frames(2).await;
    assert_eq!(init[0].kind, frame_type::SNAPSHOT);
    assert_eq!(init[1].kind, frame_type::CONTROL);
    assert_eq!(hub.size(), 1);

    let mut expired = connect(&hub, 65536);
    tokio::time::advance(Duration::from_millis(5_005)).await;
    let (frames, _) = expired.read_until_eof().await;
    assert!(frames.is_empty());
    assert_eq!(hub.size(), 1);
}

#[tokio::test]
async fn inbound_frame_cap_and_flood_close_offending_viewer() {
    let (hub, events) = shared_hub(DeliveryTiming::default(), false);
    let mut healthy = connect(&hub, 65536);
    let mut oversized = connect(&hub, 2 * 1024 * 1024);
    healthy
        .send(
            frame_type::HELLO,
            &json!({"v": 1, "label": "healthy", "versions": [1, 2]}),
        )
        .await;
    oversized
        .send(
            frame_type::HELLO,
            &json!({"v": 1, "label": "oversized", "versions": [1, 2]}),
        )
        .await;
    let _ = healthy.read_frames(2).await;
    let _ = oversized.read_frames(2).await;
    assert_eq!(hub.size(), 2);

    // Send raw frame header claiming MAX_INBOUND_FRAME + 1 payload bytes.
    let too_big_len = (MAX_INBOUND_FRAME + 1) as u32;
    let mut raw = Vec::with_capacity(5);
    raw.push(frame_type::INPUT);
    raw.extend_from_slice(&too_big_len.to_be_bytes());
    oversized.stream.write_all(&raw).await.unwrap();
    oversized.stream.flush().await.unwrap();
    let (eof, _) = oversized.read_until_eof().await;
    assert!(eof.is_empty());

    // Inbound flood of two 600 KiB frames back-to-back exceeds per-viewer inbound cap (1 MiB).
    let mut flooder = connect(&hub, 2 * 1024 * 1024);
    flooder
        .send(
            frame_type::HELLO,
            &json!({"v": 1, "label": "flooder", "versions": [1, 2]}),
        )
        .await;
    let _ = flooder.read_frames(2).await;
    let chunk = vec![b'z'; 600 * 1024];
    let f1 = wire(frame_type::INPUT, &chunk).unwrap();
    let mut combined = Vec::with_capacity(f1.len() * 2);
    combined.extend_from_slice(&f1);
    combined.extend_from_slice(&f1);
    flooder.stream.write_all(&combined).await.unwrap();
    flooder.stream.flush().await.unwrap();
    let (flood_eof, _) = flooder.read_until_eof().await;
    assert!(flood_eof.is_empty());

    tokio::time::sleep(Duration::from_millis(20)).await;
    assert_eq!(hub.size(), 1);
    healthy.send_bytes(frame_type::INPUT, b"ok").await;
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert!(
        events
            .lock()
            .unwrap()
            .inputs
            .contains(&(b"ok".to_vec(), false))
    );
}

#[tokio::test]
async fn end_respects_250ms_flush_deadline_when_stalled_and_drop_aborts_tasks() {
    let hub = basic_hub();
    let mut healthy = connect(&hub, 65536);
    let mut stalled = connect(&hub, 64);
    healthy
        .send(frame_type::HELLO, &json!({"v": 1, "label": "ok"}))
        .await;
    stalled
        .send(frame_type::HELLO, &json!({"v": 1, "label": "stalled"}))
        .await;
    let _ = healthy.read_frames(2).await;
    let _ = stalled.read_frames(2).await;

    hub.broadcast(wire(frame_type::OUTPUT, &vec![b'q'; 512]).unwrap());
    let started = tokio::time::Instant::now();
    hub.end(9, None).await;
    let elapsed = started.elapsed();
    assert!(
        elapsed >= Duration::from_millis(END_FLUSH_TIMEOUT_MS.saturating_sub(30))
            && elapsed < Duration::from_millis(END_FLUSH_TIMEOUT_MS + 500),
        "end took unexpected duration {elapsed:?}"
    );
    let (healthy_frames, _) = healthy.read_until_eof().await;
    assert_eq!(
        healthy_frames.iter().map(|f| f.kind).collect::<Vec<_>>(),
        vec![frame_type::OUTPUT, frame_type::EXIT]
    );
    assert_eq!(json_body(&healthy_frames[1]), json!({"code": 9}));
    drop(hub);

    // Dropping an active hub with idle + pending connections closes streams deterministically.
    let idle_hub = basic_hub();
    let mut idle_joined = connect(&idle_hub, 65536);
    let mut pending = connect(&idle_hub, 65536);
    idle_joined
        .send(frame_type::HELLO, &json!({"v": 1, "label": "idle"}))
        .await;
    let _ = idle_joined.read_frames(2).await;
    drop(idle_hub);

    let (j_eof, _) = tokio::time::timeout(Duration::from_millis(300), idle_joined.read_until_eof())
        .await
        .expect("idle viewer was not closed on hub drop");
    assert!(j_eof.is_empty());
    let (p_eof, _) = tokio::time::timeout(Duration::from_millis(300), pending.read_until_eof())
        .await
        .expect("pending viewer was not closed on hub drop");
    assert!(p_eof.is_empty());
}

#[tokio::test(start_paused = true)]
async fn replays_all_17_viewers_parity_json_scenarios() {
    let rows: Value = serde_json::from_str(include_str!(
        "../../../test/fixtures/sessions/viewers-parity.json"
    ))
    .unwrap();
    let rows = rows.as_array().unwrap();
    assert_eq!(rows.len(), 17);

    for (idx, row) in rows.iter().enumerate() {
        let protocol = row.get("host").map(|host| HostProtocol {
            pacer: "0.0.0-golden".into(),
            versions: serde_json::from_value(host.clone()).unwrap(),
        });
        let timing = match row.get("timing") {
            Some(t) => DeliveryTiming {
                quiet_ms: t["quietMs"].as_u64().unwrap(),
                window_ms: t["windowMs"].as_u64().unwrap(),
                timeout_ms: t["timeoutMs"].as_u64().unwrap(),
                max_window_ms: t["maxWindowMs"].as_u64().unwrap(),
            },
            None => DeliveryTiming::default(),
        };
        let refuse = row.get("refuseDeliver") == Some(&Value::Bool(true));

        let events = Arc::new(Mutex::new(Vec::<Value>::new()));
        let e_marker = Arc::clone(&events);
        let e_input = Arc::clone(&events);
        let e_resize = Arc::clone(&events);
        let e_release = Arc::clone(&events);

        let hub = Hub::new(
            protocol,
            timing,
            refuse,
            HubHandlers {
                snapshot: Box::new(|| wire(frame_type::SNAPSHOT, b"{}").unwrap()),
                marker: Box::new(move |kind, label| {
                    e_marker.lock().unwrap().push(json!([kind, label]));
                }),
                input: Box::new(move |bytes, _delivery| {
                    e_input
                        .lock()
                        .unwrap()
                        .push(json!(["input", String::from_utf8_lossy(bytes)]));
                }),
                resize: Box::new(move |cols, rows| {
                    e_resize.lock().unwrap().push(json!(["resize", cols, rows]));
                }),
                release: Box::new(move |label| {
                    e_release.lock().unwrap().push(json!(["release", label]));
                }),
                ..Default::default()
            },
        );

        let mut trace = Vec::new();
        let mut order: Vec<String> = Vec::new();
        let mut peers: Vec<(String, TestViewer)> = Vec::new();

        for step in row["steps"].as_array().unwrap() {
            let op = step[0].as_str().unwrap();
            match op {
                "advance" => {
                    let ms = step[1].as_u64().unwrap();
                    tokio::time::advance(Duration::from_millis(ms)).await;
                }
                "join" => {
                    let id = step[1].as_str().unwrap().to_string();
                    let label_arg = step.get(2).and_then(Value::as_str);
                    let mut hello = serde_json::Map::new();
                    hello.insert("v".into(), json!(1));
                    if let Some(raw_label) = label_arg {
                        if let Some(rest) = raw_label.strip_prefix("app:") {
                            hello.insert("client".into(), json!("app"));
                            hello.insert("label".into(), json!(rest));
                        } else if let Some(rest) = raw_label.strip_prefix("cli:") {
                            hello.insert("label".into(), json!(rest));
                        } else {
                            hello.insert("label".into(), json!(raw_label));
                        }
                    } else {
                        hello.insert("label".into(), json!(id));
                    }
                    if let Some(map) = step.get(3).and_then(Value::as_object) {
                        for (k, v) in map {
                            hello.insert(k.clone(), v.clone());
                        }
                    }
                    let mut v = connect(&hub, 65536);
                    v.send(frame_type::HELLO, &Value::Object(hello)).await;
                    order.push(id.clone());
                    peers.push((id, v));
                }
                "take" => {
                    let id = step[1].as_str().unwrap();
                    let (_, v) = peers.iter_mut().find(|(vid, _)| vid == id).unwrap();
                    v.send(frame_type::TAKE, &step[2]).await;
                }
                "release" => {
                    let id = step[1].as_str().unwrap();
                    let (_, v) = peers.iter_mut().find(|(vid, _)| vid == id).unwrap();
                    v.send(frame_type::RELEASE, &json!({})).await;
                }
                "input" => {
                    let id = step[1].as_str().unwrap();
                    let (_, v) = peers.iter_mut().find(|(vid, _)| vid == id).unwrap();
                    v.send_bytes(frame_type::INPUT, step[2].as_str().unwrap().as_bytes())
                        .await;
                }
                "size" => {
                    let id = step[1].as_str().unwrap();
                    let (_, v) = peers.iter_mut().find(|(vid, _)| vid == id).unwrap();
                    v.send(frame_type::SIZE, &step[2]).await;
                }
                "focus" => {
                    let id = step[1].as_str().unwrap();
                    let (_, v) = peers.iter_mut().find(|(vid, _)| vid == id).unwrap();
                    v.send(frame_type::FOCUS, &json!({})).await;
                }
                "deliver" => {
                    let id = step[1].as_str().unwrap();
                    let (_, v) = peers.iter_mut().find(|(vid, _)| vid == id).unwrap();
                    v.send(frame_type::DELIVER, step.get(2).unwrap_or(&json!({})))
                        .await;
                }
                "disconnect" => {
                    let id = step[1].as_str().unwrap();
                    let pos = peers.iter().position(|(vid, _)| vid == id).unwrap();
                    peers.remove(pos);
                }
                other => panic!("unexpected step op {other}"),
            }

            for _ in 0..32 {
                tokio::task::yield_now().await;
            }

            let mut messages = Vec::new();
            let mut drop_ids = Vec::new();
            for (vid, viewer) in &mut peers {
                let (frames, eof) = viewer.try_drain_frames().await;
                for frame in frames {
                    match frame.kind {
                        frame_type::SNAPSHOT => {}
                        frame_type::EXIT => {
                            assert!(
                                json_body(&frame)["reason"]
                                    .as_str()
                                    .unwrap()
                                    .contains("16 viewers")
                            );
                        }
                        frame_type::CONTROL | frame_type::GRANTED | frame_type::DELIVERED => {
                            messages.push(json!({"id": vid, "body": json_body(&frame)}));
                        }
                        other => panic!("unexpected frame kind {other} in scenario {idx}"),
                    }
                }
                if eof {
                    drop_ids.push(vid.clone());
                }
            }
            if !drop_ids.is_empty() {
                peers.retain(|(vid, _)| !drop_ids.contains(vid));
            }
            messages.sort_by_key(|m| order.iter().position(|id| m["id"] == *id).unwrap());

            let step_events = std::mem::take(&mut *events.lock().unwrap());
            trace.push(json!({
                "controller": hub.controller(),
                "active": hub.active(),
                "size": hub.size(),
                "events": step_events,
                "messages": messages,
            }));
        }

        assert_eq!(
            json!(trace),
            row["trace"],
            "scenario {idx} mismatch for steps {}",
            row["steps"]
        );
    }
}

trait FrameKindExt {
    fn type_kind(&self) -> u8;
}
impl FrameKindExt for Frame {
    fn type_kind(&self) -> u8 {
        self.kind
    }
}
