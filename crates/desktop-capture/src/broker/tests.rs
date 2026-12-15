#![allow(clippy::unwrap_used)]
use super::*;
use crate::png::ONE_PIXEL;

fn home(name: &str) -> PathBuf {
    PathBuf::from(format!("/nonexistent-capture-test/{name}"))
}

fn meta(mode: &str, at: i64) -> Value {
    json!({"method": mode, "scale": 1, "window_id": "1", "pid": 4242,
        "app_version": "t", "app_sha256": "0".repeat(64), "captured_at_ms": at,
        "viewport_width": 1, "viewport_height": 1})
}

fn run<T>(
    home: &Path,
    now: i64,
    f: impl FnOnce(&mut Handle<'_>) -> Result<T, CoreError>,
) -> Result<T, CoreError> {
    with_broker(home, now, f)
}

fn code<T: std::fmt::Debug>(result: Result<T, CoreError>) -> Code {
    result.unwrap_err().code
}

#[test]
fn a_capture_needs_the_workers_own_credential_and_completes_once() {
    let h = home("flow");
    let a = run(&h, 1000, |b| b.register("a")).unwrap();
    let other = run(&h, 1000, |b| b.register("b")).unwrap();
    let request = run(&h, 1000, |b| b.request("a", "main", "window", None)).unwrap();
    let id = request["request_id"].as_str().unwrap().to_owned();
    assert_eq!(request["status"], "pending");
    assert_eq!(
        code(run(&h, 1000, |b| b.claim("a", &other, None))),
        Code::NotAllowed
    );
    let claimed = run(&h, 1000, |b| b.claim("a", &a, None)).unwrap();
    assert_eq!(claimed["request_id"], id.as_str());
    // A second claimant finds nothing.
    assert_eq!(
        run(&h, 1000, |b| b.claim("a", &a, None)).unwrap(),
        Value::Null
    );
    assert_eq!(
        code(run(&h, 1000, |b| b.complete(
            &id,
            &other,
            &ONE_PIXEL,
            &meta("window", 1000),
            None
        ))),
        Code::NotAllowed
    );
    let done = run(&h, 1000, |b| {
        b.complete(&id, &a, &ONE_PIXEL, &meta("window", 1000), None)
    })
    .unwrap();
    assert_eq!(done["status"], "complete");
    assert_eq!(
        (
            done["metadata"]["width"].clone(),
            done["metadata"]["height"].clone()
        ),
        (json!(1), json!(1))
    );
    assert_eq!(run(&h, 1000, |b| b.image(&id)).unwrap(), ONE_PIXEL.to_vec());
    assert_eq!(
        code(run(&h, 1000, |b| b.complete(
            &id,
            &a,
            &ONE_PIXEL,
            &meta("window", 1000),
            None
        ))),
        Code::Conflict
    );
}

#[test]
fn requests_expire_and_a_malformed_image_is_refused() {
    let h = home("expire");
    let a = run(&h, 0, |b| b.register("a")).unwrap();
    let id = run(&h, 0, |b| b.request("a", "main", "content", None)).unwrap()["request_id"]
        .as_str()
        .unwrap()
        .to_owned();
    run(&h, 0, |b| b.claim("a", &a, None)).unwrap();
    let bad = run(&h, 0, |b| {
        b.complete(&id, &a, &[1], &meta("content", 0), None)
    });
    assert_eq!(code(bad), Code::InvalidInput);
    assert_eq!(code(run(&h, 60_001, |b| b.result(&id))), Code::NotFound);
}

#[test]
fn a_new_registration_invalidates_the_old_credential_and_bad_input_is_refused() {
    let h = home("restart");
    let old = run(&h, 0, |b| b.register("a")).unwrap();
    run(&h, 0, |b| b.register("a")).unwrap();
    assert_eq!(
        code(run(&h, 0, |b| b.claim("a", &old, None))),
        Code::NotAllowed
    );
    assert_eq!(
        code(run(&h, 0, |b| b.request(
            "a",
            "../../other",
            "window",
            None
        ))),
        Code::InvalidInput
    );
    assert_eq!(
        code(run(&h, 0, |b| b.request("a", "main", "screen", None))),
        Code::InvalidInput
    );
    assert_eq!(
        code(run(&h, 0, |b| b.request("nobody", "main", "window", None))),
        Code::NotFound
    );
    let non_ascii = "é".repeat(64);
    assert_eq!(
        code(run(&h, 0, |b| b.claim("a", &non_ascii, None))),
        Code::NotAllowed
    );
}

#[test]
fn renewal_needs_the_proof_this_run_issued() {
    let h = home("renew");
    let proof = run(&h, 0, |b| b.register("owned")).unwrap();
    // Past the lease the worker is gone, yet the proof renews it.
    assert_eq!(run(&h, 60_001, |b| Ok(b.targets())).unwrap(), json!([]));
    assert_eq!(
        run(&h, 60_001, |b| b.renew("owned", &proof)).unwrap(),
        proof
    );
    assert_eq!(
        run(&h, 60_001, |b| b.claim("owned", &proof, None)).unwrap(),
        Value::Null
    );
    assert_eq!(
        code(run(&h, 60_001, |b| b.renew("foreign", &proof))),
        Code::NotAllowed
    );
    // Another broker (a service restart) holds another key.
    reset(&h);
    assert_eq!(
        code(run(&h, 60_001, |b| b.renew("owned", &proof))),
        Code::NotAllowed
    );
    // A replaced credential cannot be renewed.
    let h2 = home("renew-2");
    let first = run(&h2, 0, |b| b.register("c")).unwrap();
    run(&h2, 0, |b| b.register("c")).unwrap();
    let replaced = run(&h2, 1, |b| b.renew("c", &first));
    assert_eq!(
        replaced.unwrap_err().message,
        "Desktop instance credential was replaced"
    );
}

#[test]
fn the_requested_window_identity_and_the_advertised_window_must_match() {
    let h = home("identity");
    let t = run(&h, 0, |b| b.register("i")).unwrap();
    let id = run(&h, 0, |b| b.request("i", "main", "window", Some("99"))).unwrap()["request_id"]
        .as_str()
        .unwrap()
        .to_owned();
    run(&h, 0, |b| b.claim("i", &t, None)).unwrap();
    let wrong = run(&h, 0, |b| {
        b.complete(&id, &t, &ONE_PIXEL, &meta("window", 0), None)
    });
    assert_eq!(
        wrong.unwrap_err().message,
        "Native window was replaced before capture"
    );
    // An advertised window with another pid is a replaced native window.
    let t = run(&h, 0, |b| b.register("j")).unwrap();
    let id = run(&h, 0, |b| b.request("j", "tray", "window", None)).unwrap()["request_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let windows = vec![Window {
        label: "tray".into(),
        window_id: "1".into(),
        pid: 7.0,
    }];
    run(&h, 0, |b| b.claim("j", &t, Some(windows))).unwrap();
    let wrong = run(&h, 0, |b| {
        b.complete(&id, &t, &ONE_PIXEL, &meta("window", 0), None)
    });
    assert_eq!(
        wrong.unwrap_err().message,
        "Capture does not match its owned native window"
    );
}

#[test]
fn metadata_must_describe_the_image_and_mode() {
    let h = home("metadata");
    let t = run(&h, 1000, |b| b.register("m")).unwrap();
    let id = run(&h, 1000, |b| b.request("m", "main", "window", None)).unwrap()["request_id"]
        .as_str()
        .unwrap()
        .to_owned();
    run(&h, 1000, |b| b.claim("m", &t, None)).unwrap();
    let go =
        |meta: Value| run(&h, 1000, |b| b.complete(&id, &t, &ONE_PIXEL, &meta, None)).unwrap_err();
    assert_eq!(
        go(json!({})).message,
        "Capture metadata is incomplete or invalid"
    );
    assert_eq!(
        go(meta("window", 999)).message,
        "Capture metadata does not describe the returned image"
    );
    assert_eq!(
        go(meta("window", 7000)).message,
        "Capture metadata does not describe the returned image"
    );
    let mut sized = meta("window", 1000);
    sized["width"] = json!(2);
    assert_eq!(
        go(sized).message,
        "Capture metadata does not describe the returned image"
    );
    assert_eq!(
        go(meta("content", 1000)).message,
        "Capture metadata or geometry is invalid"
    );
}

#[test]
fn caps_busy_and_one_upload_at_a_time() {
    let h = home("caps");
    let t = run(&h, 0, |b| b.register("a")).unwrap();
    run(&h, 0, |b| b.request("a", "main", "window", None)).unwrap();
    assert_eq!(
        code(run(&h, 0, |b| b.request("a", "tray", "window", None))),
        Code::Conflict
    );
    for n in 0..WORKERS_MAX - 1 {
        run(&h, 0, |b| b.register(&format!("w{n}"))).unwrap();
    }
    assert_eq!(
        code(run(&h, 0, |b| b.register("one-too-many"))),
        Code::Conflict
    );
    // Uploads: the claimed request is reserved once; a release gives it back.
    let h = home("uploads");
    let t = {
        drop(t);
        run(&h, 0, |b| b.register("u")).unwrap()
    };
    let id = run(&h, 0, |b| b.request("u", "main", "window", None)).unwrap()["request_id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(
        code(run(&h, 0, |b| b.begin_upload(&id, &t))),
        Code::Conflict
    );
    run(&h, 0, |b| b.claim("u", &t, None)).unwrap();
    let first = run(&h, 0, |b| b.begin_upload(&id, &t)).unwrap();
    assert_eq!(first.deadline_ms, 10_000);
    assert_eq!(
        code(run(&h, 0, |b| b.begin_upload(&id, &t))),
        Code::Conflict
    );
    // Only the holder may complete during the upload.
    assert_eq!(
        code(run(&h, 0, |b| b.complete(
            &id,
            &t,
            &ONE_PIXEL,
            &meta("window", 0),
            None
        ))),
        Code::Conflict
    );
    run(&h, 0, |b| {
        b.release_upload(&id, "someone-else");
        Ok(())
    })
    .unwrap();
    assert_eq!(
        code(run(&h, 0, |b| b.begin_upload(&id, &t))),
        Code::Conflict
    );
    run(&h, 0, |b| {
        b.release_upload(&id, &first.nonce);
        Ok(())
    })
    .unwrap();
    let again = run(&h, 0, |b| b.begin_upload(&id, &t)).unwrap();
    let done = run(&h, 0, |b| {
        b.complete(&id, &t, &ONE_PIXEL, &meta("window", 0), Some(&again.nonce))
    })
    .unwrap();
    assert_eq!(done["status"], "complete");
}

#[test]
fn a_failure_report_keeps_its_text_and_needs_a_claim() {
    let h = home("fail");
    let t = run(&h, 0, |b| b.register("f")).unwrap();
    let id = run(&h, 0, |b| b.request("f", "main", "window", None)).unwrap()["request_id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(
        code(run(&h, 0, |b| b.fail(&id, &t, "capture_failed"))),
        Code::Conflict
    );
    run(&h, 0, |b| b.claim("f", &t, None)).unwrap();
    let failed = run(&h, 0, |b| b.fail(&id, &t, "window_unavailable")).unwrap();
    assert_eq!(
        (failed["status"].clone(), failed["error"].clone()),
        (json!("failed"), json!("window_unavailable"))
    );
    assert_eq!(code(run(&h, 0, |b| b.image(&id))), Code::Conflict);
}

#[test]
fn the_result_keeps_the_typescript_key_order() {
    let h = home("order");
    let t = run(&h, 5, |b| b.register("o")).unwrap();
    let sent = run(&h, 5, |b| b.request("o", "main", "window", Some("12"))).unwrap();
    let keys: Vec<&str> = sent
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        keys,
        [
            "created_at_ms",
            "window_id",
            "request_id",
            "client_id",
            "window",
            "mode",
            "expires_at",
            "status"
        ]
    );
    assert_eq!(sent["expires_at"], 60_005);
    let _ = t;
}
