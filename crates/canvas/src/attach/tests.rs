#![allow(clippy::unwrap_used)]
use crate::{attach, comment_tests::F, comments, deliver, wait};
use pacer_foundation::api::Code;
use serde_json::json;
#[tokio::test]
async fn leases_conflict_renew_and_expire_at_sixty_seconds() {
    let f = F::new().await;
    let mut ctx = f.ctx.clone();
    ctx.env.remove("PACER_INTERNAL_MSG_CALLER_AUTH");
    let a = attach::attach_op(&ctx, json!({"id":f.id})).await.unwrap()["attachment"].clone();
    assert_eq!(
        attach::attach_op(&ctx, json!({"id":f.id}))
            .await
            .unwrap_err()
            .code,
        Code::Conflict
    );
    ctx.now += 59.0;
    let renewed = attach::attach_op(&ctx, json!({"id":f.id,"lease":a["lease"]}))
        .await
        .unwrap();
    assert_eq!(renewed["attachment"]["lease"], a["lease"]);
    ctx.now += 59.0;
    assert_eq!(
        attach::attach_op(&ctx, json!({"id":f.id}))
            .await
            .unwrap_err()
            .code,
        Code::Conflict
    );
    ctx.now += 1.0;
    let b = attach::attach_op(&ctx, json!({"id":f.id})).await.unwrap()["attachment"].clone();
    assert_ne!(b["lease"], a["lease"]);
    assert_eq!(
        attach::detach_op(&ctx, json!({"id":f.id,"lease":a["lease"]}))
            .await
            .unwrap(),
        json!({"detached":false})
    );
    let p = crate::ops::project_get(&ctx, json!({"id":f.id}))
        .await
        .unwrap();
    assert!(p["attachments"][0].get("lease").is_none());
    let out = std::fs::read_to_string(ctx.pacer_home.join("link/outbox.jsonl")).unwrap();
    assert!(!out.contains(a["lease"].as_str().unwrap()));
    assert!(!out.contains(b["lease"].as_str().unwrap()));
}
#[tokio::test]
async fn handovers_repeat_until_confirmed_by_their_holder() {
    let f = F::new().await;
    let t = f.add("once").await;
    let mut ctx = f.ctx.at_now();
    ctx.env.remove("PACER_INTERNAL_MSG_CALLER_AUTH");
    let a = attach::attach_op(&ctx, json!({"id":f.id})).await.unwrap()["attachment"].clone();
    let db = comments::db(&ctx).unwrap();
    let batch = comments::new_id("cbt");
    let ids = vec![t["id"].as_str().unwrap().to_owned()];
    db.execute("INSERT INTO canvas_batches(id,project_id,view,thread_ids,sender,state,at) VALUES(?,?,'base',?,'human','queued',?)",rusqlite::params![batch,f.id,json!(ids).to_string(),ctx.now]).unwrap();
    comments::set_delivery(
        &db,
        ctx.now,
        &ids,
        "queued",
        comments::Delivery {
            batch: Some(&batch),
            ..Default::default()
        },
    )
    .unwrap();
    let p = json!({"id":f.id,"lease":a["lease"],"timeout_s":1});
    let first = wait::wait(&ctx, p.clone()).await.unwrap();
    assert_eq!(first["hand_over"], batch);
    assert_eq!(first["timedOut"], false);
    assert_eq!(wait::wait(&ctx, p.clone()).await.unwrap(), first);
    let mut wrong = a.clone();
    wrong["lease"] = comments::new_id("cat").into();
    assert!(
        deliver::confirm(&ctx, &wrong, Some(&batch), &[])
            .unwrap()
            .is_empty()
    );
    let result = wait::wait(
        &ctx,
        json!({"id":f.id,"lease":a["lease"],"confirm":batch,"timeout_s":1}),
    )
    .await
    .unwrap();
    assert_eq!(result["timedOut"], true);
    assert_eq!(result["hand_over"], serde_json::Value::Null);
    assert_eq!(
        comments::load(&db, t["id"].as_str().unwrap()).unwrap()["delivery"],
        "read"
    );
    assert!(attach::of(&db, &f.id, "base").unwrap().unwrap()["waitingUntil"].is_null());
}
#[tokio::test]
async fn four_waits_and_cancellation_leave_the_last_wait_marked() {
    let f = F::new().await;
    let mut ctx = f.ctx.at_now();
    ctx.env.remove("PACER_INTERNAL_MSG_CALLER_AUTH");
    let a = attach::attach_op(&ctx, json!({"id":f.id})).await.unwrap()["attachment"].clone();
    let p = json!({"id":f.id,"lease":a["lease"],"timeout_s":10});
    let mut handles = Vec::new();
    for _ in 0..4 {
        let c = ctx.clone();
        let p = p.clone();
        handles.push(tokio::spawn(async move { wait::wait(&c, p).await }));
    }
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    assert_eq!(wait::wait(&ctx, p).await.unwrap_err().code, Code::Conflict);
    let first = handles.remove(0);
    first.abort();
    let _ = first.await;
    let db = comments::db(&ctx).unwrap();
    assert!(!attach::of(&db, &f.id, "base").unwrap().unwrap()["waitingUntil"].is_null());
    for handle in handles {
        handle.abort();
        let _ = handle.await;
    }
    assert!(attach::of(&db, &f.id, "base").unwrap().unwrap()["waitingUntil"].is_null());
}
