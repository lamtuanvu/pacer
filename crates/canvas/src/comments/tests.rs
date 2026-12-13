#![allow(clippy::unwrap_used)]
use crate::{comment_ops, comments, files, ops, store};
use pacer_foundation::{Ctx, api::Code};
use serde_json::{Value, json};
pub(crate) struct F {
    pub _tmp: tempfile::TempDir,
    pub ctx: Ctx,
    pub id: String,
    pub anchor: Value,
}
impl F {
    pub(crate) async fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("project");
        std::fs::create_dir(&root).unwrap();
        files::write_index(&root,&json!({"v":1,"name":"Design","boards":[{"id":"one","file":"one.html","title":"One","x":0,"y":0,"w":320,"h":600,"status":"draft"}]})).unwrap();
        std::fs::write(root.join("one.html"), "one").unwrap();
        let mut ctx = Ctx::with(
            tmp.path().join("home"),
            tmp.path().join("pacer"),
            Default::default(),
            100.0,
        );
        ctx.env
            .insert("PACER_INTERNAL_MSG_CALLER_AUTH".into(), "app".into());
        let s = ops::project_open(&ctx, json!({"path":root})).await.unwrap();
        Self {
            _tmp: tmp,
            ctx,
            id: s["project"]["id"].as_str().unwrap().into(),
            anchor: json!({"board":"one","file":"one.html","view":"base","boardX":1,"boardY":2}),
        }
    }
    pub(crate) async fn add(&self, request: &str) -> Value {
        comment_ops::add(
            &self.ctx,
            json!({"id":self.id,"anchor":self.anchor,"text":"private draft","request_id":request}),
        )
        .await
        .unwrap()["thread"]
            .clone()
    }
}
#[tokio::test]
async fn request_retries_reply_cas_and_draft_privacy() {
    let f = F::new().await;
    let before = store::project(&store::db(&f.ctx).unwrap(), &f.id).unwrap()["rev"].clone();
    let t = f.add("r1").await;
    assert_eq!(t, f.add("r1").await);
    let mismatch = comment_ops::add(
        &f.ctx,
        json!({"id":f.id,"anchor":f.anchor,"text":"changed","request_id":"r1"}),
    )
    .await
    .unwrap_err();
    assert_eq!(mismatch.code, Code::Conflict);
    assert!(comments::agent_thread(t.clone()).is_none());
    let p = json!({"thread":t["id"],"text":"reply","request_id":"r2","expect_rev":0});
    let replied = comment_ops::reply(&f.ctx, p.clone()).await.unwrap();
    assert_eq!(comment_ops::reply(&f.ctx, p).await.unwrap(), replied);
    assert_eq!(
        comment_ops::reply(
            &f.ctx,
            json!({"thread":t["id"],"text":"another","expect_rev":0})
        )
        .await
        .unwrap_err()
        .code,
        Code::Conflict
    );
    assert_eq!(
        store::project(&store::db(&f.ctx).unwrap(), &f.id).unwrap()["rev"],
        before
    );
    let out = std::fs::read_to_string(f.ctx.pacer_home.join("link/outbox.jsonl")).unwrap();
    assert!(!out.contains("private draft"));
    assert!(!out.contains("\"anchor\""));
}
#[tokio::test]
async fn agent_visibility_recorded_revision_and_person_only_resolution() {
    let f = F::new().await;
    let t = f.add("r1").await;
    let mut agent = f.ctx.clone();
    agent.env.remove("PACER_INTERNAL_MSG_CALLER_AUTH");
    assert_eq!(
        comment_ops::list(&agent, json!({"id":f.id})).await.unwrap()["threads"],
        json!([])
    );
    assert_eq!(
        comment_ops::reply(&agent, json!({"thread":t["id"],"text":"reply"}))
            .await
            .unwrap_err()
            .code,
        Code::NotFound
    );
    let db = comments::db(&f.ctx).unwrap();
    let ids = vec![t["id"].as_str().unwrap().to_owned()];
    comments::set_delivery(&db, 100.0, &ids, "delivered", Default::default()).unwrap();
    let sent = comment_ops::list(&agent, json!({"id":f.id})).await.unwrap();
    assert_eq!(sent["threads"].as_array().unwrap().len(), 1);
    assert_eq!(
        comment_ops::set_state(
            &agent,
            json!({"thread":t["id"],"state":"addressed","revision":"f".repeat(64)})
        )
        .await
        .unwrap_err()
        .code,
        Code::InvalidInput
    );
    let revisions = store::revisions(&db, &f.id, "one.html", None).unwrap();
    let addressed = comment_ops::set_state(
        &agent,
        json!({"thread":t["id"],"state":"addressed","revision":revisions[0]["hash"]}),
    )
    .await
    .unwrap();
    assert_eq!(addressed["thread"]["delivery"], "addressed");
    for state in ["resolved", "open"] {
        assert_eq!(
            comment_ops::set_state(&agent, json!({"thread":t["id"],"state":state}))
                .await
                .unwrap_err()
                .code,
            Code::NotAllowed
        );
    }
    comment_ops::set_state(&f.ctx, json!({"thread":t["id"],"state":"resolved"}))
        .await
        .unwrap();
    assert_eq!(
        comment_ops::set_state(
            &agent,
            json!({"thread":t["id"],"state":"addressed","revision":revisions[0]["hash"]})
        )
        .await
        .unwrap_err()
        .code,
        Code::NotAllowed
    );
}
#[tokio::test]
async fn utf16_caps_anchor_ranges_pagination_and_closed_projects() {
    let f = F::new().await;
    assert_eq!(
        comment_ops::add(
            &f.ctx,
            json!({"id":f.id,"anchor":f.anchor,"text":"😀".repeat(2001)})
        )
        .await
        .unwrap_err()
        .code,
        Code::InvalidInput
    );
    let mut a = f.anchor.clone();
    a["relX"] = 1.1.into();
    assert_eq!(
        comment_ops::add(&f.ctx, json!({"id":f.id,"anchor":a,"text":"text"}))
            .await
            .unwrap_err()
            .code,
        Code::InvalidInput
    );
    let t = f.add("r1").await;
    f.add("r2").await;
    let page = comment_ops::list(&f.ctx, json!({"id":f.id,"limit":1}))
        .await
        .unwrap();
    assert_eq!(page["more"], true);
    let next = comment_ops::list(&f.ctx, json!({"id":f.id,"after":t["id"],"limit":1}))
        .await
        .unwrap();
    assert_eq!(next["more"], false);
    ops::project_close(&f.ctx, json!({"id":f.id}))
        .await
        .unwrap();
    assert_eq!(
        comment_ops::list(&f.ctx, json!({"id":f.id}))
            .await
            .unwrap_err()
            .code,
        Code::NotFound
    );
}
#[tokio::test]
async fn executor_sees_own_and_base_and_only_answers_unheld_base() {
    let f = F::new().await;
    let db = comments::db(&f.ctx).unwrap();
    let root = std::path::PathBuf::from(
        store::project(&db, &f.id).unwrap()["root"]
            .as_str()
            .unwrap(),
    );
    let tid = "t-20261214-100000-aaaa";
    let other = "t-20261214-100000-bbbb";
    pacer_store::TaskStore::open(&f.ctx.pacer_home).unwrap().insert(&json!({"id":tid,"rev":1,"state":"running","createdAt":1.0,"brief":{"repo":root,"goal":"design"},"attempts":[],"worktree":root,"executor":"fixture"}),1.0).unwrap();
    let base = f.add("base").await;
    let mut own_anchor = f.anchor.clone();
    own_anchor["view"] = format!("task:{tid}").into();
    let own = comments::add(&f.ctx, &f.id, own_anchor, "own", "human", Some("own")).unwrap();
    let mut sibling = f.anchor.clone();
    sibling["view"] = format!("task:{other}").into();
    let sibling =
        comments::add(&f.ctx, &f.id, sibling, "sibling", "human", Some("sibling")).unwrap();
    let ids = [&base, &own, &sibling]
        .iter()
        .map(|t| t["id"].as_str().unwrap().to_owned())
        .collect::<Vec<_>>();
    comments::set_delivery(&db, 100.0, &ids, "delivered", Default::default()).unwrap();
    let mut ctx = f.ctx.clone();
    ctx.env.insert("PACER_ROLE".into(), "executor".into());
    ctx.env.insert("PACER_TASK_ID".into(), tid.into());
    let list = comment_ops::list(&ctx, json!({"id":f.id})).await.unwrap();
    assert_eq!(list["threads"].as_array().unwrap().len(), 2);
    assert_eq!(list["threads"][0]["id"], base["id"]);
    assert_eq!(list["threads"][1]["id"], own["id"]);
    assert_eq!(
        comment_ops::reply(&ctx, json!({"thread":sibling["id"],"text":"no"}))
            .await
            .unwrap_err()
            .code,
        Code::NotFound
    );
    assert_eq!(
        comment_ops::reply(&ctx, json!({"thread":base["id"],"text":"yes"}))
            .await
            .unwrap()["thread"]["comments"][1]["author"],
        format!("task:{tid}")
    );
    // Pacer may give the task comments from another view without exposing every sibling.
    comments::set_delivery(
        &db,
        100.0,
        &[ids[2].clone()],
        "delivered",
        comments::Delivery {
            sent_to: Some(&format!("task:{tid}")),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        comment_ops::list(&ctx, json!({"id":f.id})).await.unwrap()["threads"]
            .as_array()
            .unwrap()
            .len(),
        3
    );
    assert!(
        comment_ops::reply(&ctx, json!({"thread":sibling["id"],"text":"sent to me"}))
            .await
            .is_ok()
    );
}
#[tokio::test]
async fn numeric_json_spellings_and_canonical_anchor_requests_match_typescript() {
    let f = F::new().await;
    let first = f.add("anchor-order").await;
    let mut a = f.anchor.clone();
    a["boardX"] = 1.0.into();
    a["boardY"] = 2.0.into();
    let retry = comment_ops::add(
        &f.ctx,
        json!({"id":f.id,"anchor":a,"text":"private draft","request_id":"anchor-order"}),
    )
    .await
    .unwrap();
    assert_eq!(retry["thread"]["id"], first["id"]);
    assert!(
        comment_ops::list(&f.ctx, json!({"id":f.id,"limit":1.0}))
            .await
            .is_ok()
    );
    assert!(
        comment_ops::reply(
            &f.ctx,
            json!({"thread":first["id"],"text":"numeric revision","expect_rev":0.0})
        )
        .await
        .is_ok()
    );
}
