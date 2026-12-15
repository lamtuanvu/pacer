use super::*;

fn home(name: &str) -> PathBuf {
    PathBuf::from(format!("/nonexistent-broker-test/{name}"))
}

fn enroll(home: &Path, now: f64, kind: &str, window: &str) -> (String, String) {
    let reply = with_broker(home, now, |b| b.enroll(kind, window, &[])).unwrap();
    (
        reply["client_id"].as_str().unwrap().to_owned(),
        reply["worker_token"].as_str().unwrap().to_owned(),
    )
}

#[test]
fn a_wrong_token_is_refused_and_the_request_stays_pending() {
    let home = home("wrong-token");
    let (id, token) = enroll(&home, 100.0, "app", "main");
    let action = json!({"type": "theme.get"});
    let request = with_broker(&home, 100.0, |b| b.request(&id, action)).unwrap();
    let rid = request["request_id"].as_str().unwrap().to_owned();
    let bad = "0".repeat(64);
    let error = with_broker(&home, 101.0, |b| b.claim(&id, &bad)).unwrap_err();
    assert_eq!(error.code, Code::NotAllowed);
    let seen = with_broker(&home, 101.0, |b| b.result(&rid)).unwrap();
    assert_eq!(seen["status"], "pending");
    let claimed = with_broker(&home, 101.0, |b| b.claim(&id, &token)).unwrap();
    assert_eq!(claimed["status"], "claimed");
}

#[test]
fn a_claimed_request_never_completed_times_out() {
    let home = home("timeout");
    let (id, token) = enroll(&home, 100.0, "app", "main");
    let rid = with_broker(&home, 100.0, |b| b.request(&id, json!({"type": "quit"})))
        .map(|v| v["request_id"].clone());
    // A web page may not quit: the request was refused, so nothing was stored.
    assert!(rid.is_err());
    let request = with_broker(&home, 100.0, |b| {
        b.request(&id, json!({"type": "theme.get"}))
    })
    .unwrap();
    let rid = request["request_id"].as_str().unwrap().to_owned();
    with_broker(&home, 101.0, |b| b.claim(&id, &token)).unwrap();
    let seen = with_broker(&home, 131.0, |b| b.result(&rid)).unwrap();
    assert_eq!(seen["status"], "failed");
    assert_eq!(seen["error"], "client_timeout");
    // Past the keep window the request is gone.
    let gone = with_broker(&home, 200.0, |b| b.result(&rid)).unwrap_err();
    assert_eq!(gone.code, Code::NotFound);
}

#[test]
fn the_worker_cap_makes_the_next_enrol_a_conflict() {
    let home = home("cap");
    for _ in 0..WORKERS_MAX {
        enroll(&home, 100.0, "app", "main");
    }
    let error = with_broker(&home, 100.0, |b| b.enroll("app", "main", &[])).unwrap_err();
    assert_eq!(error.code, Code::Conflict);
    // A lease that ran out frees its slot.
    let ok = with_broker(&home, 200.0, |b| b.enroll("app", "main", &[]));
    assert!(ok.is_ok());
}

#[test]
fn canvas_workers_live_longer_and_are_no_target() {
    let home = home("canvas");
    let features = vec!["canvas.report:cnv_abcdefghij".to_owned()];
    let reply = with_broker(&home, 100.0, |b| b.enroll("app", "main", &features)).unwrap();
    let id = reply["client_id"].as_str().unwrap().to_owned();
    assert_eq!(
        with_broker(&home, 100.0, |b| Ok(b.targets())).unwrap(),
        json!([])
    );
    let error = with_broker(&home, 100.0, |b| {
        b.request(&id, json!({"type": "theme.get"}))
    })
    .unwrap_err();
    assert_eq!(error.code, Code::NotFound);
    // 149 s on: a page worker (60 s) would be gone, a canvas worker (150 s) is not.
    let (page, _) = enroll(&home, 100.0, "app", "main");
    let alive = with_broker(&home, 249.0, |b| Ok(b.workers_alive(&[&id, &page]))).unwrap();
    assert_eq!(alive, vec![true, false]);
    let gone = with_broker(&home, 251.0, |b| Ok(b.workers_alive(&[&id]))).unwrap();
    assert_eq!(gone, vec![false]);
}

#[test]
fn tokens_are_random_hex_and_state_is_per_home() {
    let one = home("tokens-1");
    let (a, ta) = enroll(&one, 1.0, "app", "main");
    let (_, tb) = enroll(&one, 1.0, "app", "main");
    assert_eq!(ta.len(), 64);
    assert_ne!(ta, tb);
    let other = home("tokens-2");
    let error = with_broker(&other, 1.0, |b| b.claim(&a, &ta)).unwrap_err();
    assert_eq!(error.code, Code::NotAllowed);
    assert!(same_token(&ta, &ta) && !same_token(&ta, &tb) && !same_token(&ta, "x"));
}

fn request_for(home: &Path, now: f64, id: &str, action: Value) -> Result<Value, CoreError> {
    with_broker(home, now, |b| b.request(id, action))
}

#[test]
fn navigation_is_refused_for_a_tray_and_native_actions_for_a_page() {
    let home = home("refusals");
    let (tray, _) = enroll(&home, 1.0, "desktop", "tray");
    let nav = json!({"type": "navigate", "route": "/x"});
    let error = request_for(&home, 1.0, &tray, nav).unwrap_err();
    assert_eq!(error.code, Code::NotAllowed);
    assert!(error.hint.is_some());
    let (app, _) = enroll(&home, 1.0, "app", "main");
    for kind in ["window", "tray", "quit", "launch-at-login"] {
        let error = request_for(&home, 1.0, &app, json!({"type": kind})).unwrap_err();
        assert_eq!(error.code, Code::NotAllowed, "{kind}");
        assert_eq!(error.message, "A native desktop client is required");
    }
    let (desktop, _) = enroll(&home, 1.0, "desktop", "main");
    assert!(request_for(&home, 1.0, &desktop, json!({"type": "quit"})).is_ok());
    let unknown = request_for(&home, 1.0, "nobody", json!({"type": "theme.get"}));
    assert_eq!(unknown.unwrap_err().code, Code::NotFound);
}

#[test]
fn one_open_request_per_client_and_a_global_cap() {
    let home = home("caps");
    let (id, token) = enroll(&home, 1.0, "app", "main");
    let theme = json!({"type": "theme.get"});
    let first = request_for(&home, 1.0, &id, theme.clone()).unwrap();
    let busy = request_for(&home, 1.0, &id, theme.clone()).unwrap_err();
    assert_eq!(busy.code, Code::Conflict);
    // Once it completes the client takes another.
    with_broker(&home, 1.0, |b| b.claim(&id, &token)).unwrap();
    let rid = first["request_id"].as_str().unwrap().to_owned();
    with_broker(&home, 1.0, |b| b.complete(&rid, &token, None, None)).unwrap();
    assert!(request_for(&home, 1.0, &id, theme.clone()).is_ok());
    // 256 stored requests (completed ones count until pruned) make the next one a conflict.
    let home = self::home("caps-256");
    let workers: Vec<(String, String)> = (0..WORKERS_MAX)
        .map(|_| enroll(&home, 1.0, "app", "main"))
        .collect();
    for _ in 0..REQUESTS_MAX / WORKERS_MAX {
        for (c, t) in &workers {
            let sent = request_for(&home, 1.0, c, theme.clone()).unwrap();
            let rid = sent["request_id"].as_str().unwrap().to_owned();
            with_broker(&home, 1.0, |b| b.claim(c, t)).unwrap();
            with_broker(&home, 1.0, |b| b.complete(&rid, t, None, None)).unwrap();
        }
    }
    let error = request_for(&home, 1.0, &workers[0].0, theme).unwrap_err();
    assert_eq!(error.code, Code::Conflict);
}

#[test]
fn claim_and_complete_renew_the_lease_and_reject_misuse() {
    let home = home("renew");
    let (id, token) = enroll(&home, 100.0, "app", "main");
    assert_eq!(
        with_broker(&home, 150.0, |b| b.claim(&id, &token)).unwrap(),
        Value::Null
    );
    // Renewed at 150 s: still enrolled at 200 s (a 60 s lease from 100 s would be gone).
    let theme = json!({"type": "theme.get"});
    let sent = request_for(&home, 200.0, &id, theme).unwrap();
    let rid = sent["request_id"].as_str().unwrap().to_owned();
    // Complete before a claim is a conflict; a wrong token is not_allowed and changes nothing.
    let early = with_broker(&home, 200.0, |b| b.complete(&rid, &token, None, None));
    assert_eq!(early.unwrap_err().code, Code::Conflict);
    with_broker(&home, 200.0, |b| b.claim(&id, &token)).unwrap();
    let bad = "f".repeat(64);
    let error = with_broker(&home, 200.0, |b| b.complete(&rid, &bad, None, None)).unwrap_err();
    assert_eq!(error.code, Code::NotAllowed);
    assert_eq!(
        with_broker(&home, 200.0, |b| b.result(&rid)).unwrap()["status"],
        "claimed"
    );
    let done = with_broker(&home, 200.0, |b| {
        b.complete(&rid, &token, None, Some("client_failed"))
    })
    .unwrap();
    assert_eq!(
        (done["status"].clone(), done["error"].clone()),
        (json!("failed"), json!("client_failed"))
    );
    let again = with_broker(&home, 200.0, |b| b.complete(&rid, &token, None, None));
    assert_eq!(again.unwrap_err().code, Code::Conflict);
    let missing = with_broker(&home, 200.0, |b| b.complete("none", &token, None, None));
    assert_eq!(missing.unwrap_err().code, Code::NotFound);
}

#[test]
fn the_oldest_canvas_worker_is_evicted_at_the_cap() {
    let home = home("evict");
    let mut ids = Vec::new();
    for i in 0..CANVAS_WORKERS_MAX {
        let features = vec![format!(
            "canvas.report:cnv_abcdefghi{}",
            (b'a' + (i % 20) as u8) as char
        )];
        let r = with_broker(&home, 100.0, |b| b.enroll("app", "main", &features)).unwrap();
        ids.push(r["client_id"].as_str().unwrap().to_owned());
    }
    // Equal expiry: the first enrolled goes.
    let features = vec!["canvas.report:cnv_abcdefghij".to_owned()];
    let new = with_broker(&home, 100.0, |b| b.enroll("app", "main", &features)).unwrap();
    let alive = with_broker(&home, 100.0, |b| {
        Ok(b.workers_alive(&ids.iter().map(String::as_str).collect::<Vec<_>>()))
    })
    .unwrap();
    assert!(!alive[0] && alive[1..].iter().all(|a| *a));
    assert!(knows_worker(
        &home,
        100.0,
        new["client_id"].as_str().unwrap()
    ));
    assert!(!knows_worker(&home, 100.0, "other"));
}
