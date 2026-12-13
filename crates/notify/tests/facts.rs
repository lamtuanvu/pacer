#![allow(clippy::unwrap_used)]
use pacer_events::{Notifier, RecordingNotifier};
use pacer_foundation::{Ctx, fsutil};
use pacer_notify::{apply_attention, change_attention, decide_and_notify};
use pacer_read_model::{Probes, ReadModel, SnapshotInput, StatusInput};
use serde_json::{Value, json};
use std::sync::Arc;

fn snapshot(model: &mut ReadModel, ctx: &Ctx) -> Value {
    let p = Probes {
        setup: json!({"items":[]}),
        policy: Value::Null,
        machine: Value::Null,
        service: Value::Null,
        desktop_updates: vec![],
        service_installed: false,
        can_pair: false,
        sessions: Default::default(),
    };
    model
        .snapshot(
            ctx,
            SnapshotInput::new(&p, StatusInput::Provided(json!({}))),
            "UTC".parse().unwrap(),
            &|_| false,
        )
        .unwrap()
        .snapshot
}
fn task(id: &str, state: &str, at: f64) -> Value {
    json!({"id":id,"rev":1,"title":id,"state":state,"createdAt":at,"brief":{"goal":id,"repo":"/tmp/fixture"},"attempts":[],"source":"ui"})
}
#[test]
fn complete_producer_keeps_snooze_outside_window_and_supplies_discovery_and_update() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = Ctx::with(
        dir.path().into(),
        dir.path().join("pacer"),
        Default::default(),
        1_000_000.0,
    );
    let mut model = ReadModel::new();
    model
        .store(&ctx)
        .unwrap()
        .insert(
            &task("t-20261213-000000-abcd", "failed", ctx.now - 100.0),
            ctx.now,
        )
        .unwrap();
    let first = snapshot(&mut model, &ctx);
    let facts = model
        .attention_facts(&ctx, &first, false, &Value::Null, &|_| false)
        .unwrap();
    let raised = facts.derive(ctx.now);
    let visible = apply_attention(&ctx, &raised).unwrap();
    assert!(
        visible
            .iter()
            .any(|i| i["id"] == "failed:t-20261213-000000-abcd")
    );
    change_attention(&ctx, &visible, "failed:t-20261213-000000-abcd", Some("1h")).unwrap();
    for i in 0..205 {
        model
            .store(&ctx)
            .unwrap()
            .insert(
                &task(&format!("t-20261213-000100-{i:04x}"), "done", ctx.now),
                ctx.now,
            )
            .unwrap();
    }
    fsutil::write_private(&ctx.pacer_home.join("discovery/state.json"), &serde_json::to_vec(&json!({"enabled":true,"seen":{"peer":{"discoveryId":"peer","name":"Fixture","network":"net","promptedAt":ctx.now - 1.0}},"networks":{},"silenced":{}})).unwrap()).unwrap();
    let view = snapshot(&mut model, &ctx);
    assert!(
        !view["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["id"] == "t-20261213-000000-abcd")
    );
    let facts = model
        .attention_facts(
            &ctx,
            &view,
            false,
            &json!({"available":true,"latest":"9"}),
            &|_| false,
        )
        .unwrap();
    assert!(facts.derive(ctx.now).iter().any(|i| i["id"] == "update:9"));
    fsutil::write_private(
        &ctx.pacer_home.join("settings.json"),
        br#"{"notifications":"all"}"#,
    )
    .unwrap();
    let recorder = Arc::new(RecordingNotifier::new());
    let notifier: Arc<dyn Notifier> = recorder.clone();
    decide_and_notify(&ctx, &facts, &[], &notifier).unwrap();
    let store: Value = fsutil::read_json(&ctx.pacer_home.join("state/attention.json")).unwrap();
    assert_eq!(
        store["failed:t-20261213-000000-abcd"]["snoozedUntil"].as_f64(),
        Some(ctx.now + 3600.0)
    );
    assert!(
        recorder
            .messages()
            .iter()
            .any(|m| m.title == "Found pacer on Fixture")
    );
    assert!(
        !recorder
            .messages()
            .iter()
            .any(|m| m.title.contains("t-20261213-000000-abcd"))
    );
    // Unknown domains are outside this producer's authority.
    let mut store = store;
    store["future:x"] = json!({"since":1,"dismissedSince":1});
    fsutil::write_private(
        &ctx.pacer_home.join("state/attention.json"),
        &serde_json::to_vec(&store).unwrap(),
    )
    .unwrap();
    decide_and_notify(&ctx, &facts, &[], &notifier).unwrap();
    let after: Value = fsutil::read_json(&ctx.pacer_home.join("state/attention.json")).unwrap();
    assert_eq!(after["future:x"], store["future:x"]);
}

#[test]
fn complete_producer_composes_structured_questions_and_canvas_before_tick() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = Ctx::with(
        dir.path().into(),
        dir.path().join("pacer"),
        Default::default(),
        1_000_000.0,
    );
    let mut model = ReadModel::new();
    let id = "t-20261213-000000-abcd";
    let mut asker = task(id, "needs_input", ctx.now - 10.0);
    asker["question"] = json!({"text":"Ordinary poison", "at":ctx.now - 10.0});
    model.store(&ctx).unwrap().insert(&asker, ctx.now).unwrap();
    model.store(&ctx).unwrap().connection().unwrap().execute_batch(
        "CREATE TABLE workflow_runs(id TEXT PRIMARY KEY, workflow TEXT, version INTEGER, repo TEXT, brief TEXT, title TEXT, status TEXT, reason TEXT, loops TEXT, rev INTEGER, created_at REAL, updated_at REAL);
         CREATE TABLE workflow_questions(id TEXT PRIMARY KEY, run_id TEXT, step_id TEXT, attempt INTEGER, branch TEXT, asker_task_id TEXT, asker_kind TEXT, text TEXT, answer_type TEXT, options TEXT, recommended TEXT, blocks TEXT, artifact TEXT, answerer TEXT, chain TEXT, suggested TEXT, answer TEXT, answered_by TEXT, status TEXT, rev INTEGER, created_at REAL, answered_at REAL);
         INSERT INTO workflow_runs VALUES('run_testxxxx','test',1,'/tmp/fixture','B','Ship','running',NULL,'{}',1,999990,999990);
         INSERT INTO workflow_questions VALUES('q_askerxxxx','run_testxxxx','ask',1,NULL,'t-20261213-000000-abcd','executor','Structured choice','single',NULL,NULL,'step',NULL,'person','[]',NULL,NULL,NULL,'open',1,999990,NULL);
         INSERT INTO workflow_questions VALUES('q_soloxxxxx','run_testxxxx','solo',1,NULL,NULL,'executor','Standalone choice','single',NULL,NULL,'branch',NULL,'person','[]',NULL,NULL,NULL,'open',1,999990,NULL);
         CREATE TABLE canvas_projects(id TEXT, name TEXT);
         CREATE TABLE canvas_threads(id TEXT, delivery TEXT, state TEXT, batch_id TEXT);
         CREATE TABLE canvas_batches(id TEXT, project_id TEXT, view TEXT, thread_ids TEXT, state TEXT, at REAL, target TEXT, handed_to TEXT, handed_at REAL);
         CREATE TABLE canvas_attachments(project_id TEXT, view TEXT, lease TEXT, task_id TEXT);
         INSERT INTO canvas_projects VALUES('cnv_a','Site');
         INSERT INTO canvas_threads VALUES('thread','queued','open','batch');
         INSERT INTO canvas_batches VALUES('batch','cnv_a','base','[\"thread\"]','queued',999600,NULL,NULL,NULL);"
    ).unwrap();
    let view = snapshot(&mut model, &ctx);
    let facts = model
        .attention_facts(&ctx, &view, false, &Value::Null, &|_| false)
        .unwrap();
    let items = facts.derive(ctx.now);
    assert!(!items.iter().any(|i| i["id"] == format!("question:{id}")));
    for key in ["q_askerxxxx", "q_soloxxxxx"] {
        assert!(
            items.iter().any(|i| i["question"]["id"] == key),
            "{items:?}"
        );
    }
    assert!(
        items
            .iter()
            .any(|i| i["id"] == "canvas_delivery:cnv_a/base")
    );
    let recorder = Arc::new(RecordingNotifier::new());
    let notifier: Arc<dyn Notifier> = recorder.clone();
    decide_and_notify(&ctx, &facts, &[], &notifier).unwrap();
    assert_eq!(recorder.messages().len(), 3, "{:?}", recorder.messages());
    assert!(
        !recorder
            .messages()
            .iter()
            .any(|m| m.body == "Ordinary poison")
    );
    let store: Value = fsutil::read_json(&ctx.pacer_home.join("state/attention.json")).unwrap();
    assert!(store.get("canvas_delivery:cnv_a/base").is_some());
}

#[test]
fn dismiss_committed_before_barrier_releases_selection_suppresses_delivery() {
    use std::sync::Barrier;
    let dir = tempfile::tempdir().unwrap();
    let ctx = Ctx::with(
        dir.path().into(),
        dir.path().join("pacer"),
        Default::default(),
        1000.0,
    );
    let view = json!({"tasks":[{"id":"t1","state":"needs_input","source":"ui","title":"Task","goal":"Task","updatedAt":10,"question":{"text":"Input needed","at":10}}]});
    let facts = pacer_read_model::attention::Facts::partial(&view);
    let visible = apply_attention(&ctx, &facts.derive(ctx.now)).unwrap();
    let ready = Arc::new(Barrier::new(2));
    let committed = Arc::new(Barrier::new(2));
    let recorder = Arc::new(RecordingNotifier::new());
    let worker = {
        let ctx = ctx.clone();
        let ready = ready.clone();
        let committed = committed.clone();
        let notifier: Arc<dyn Notifier> = recorder.clone();
        std::thread::spawn(move || {
            ready.wait();
            committed.wait();
            decide_and_notify(&ctx, &facts, &[], &notifier).unwrap();
        })
    };
    ready.wait();
    change_attention(&ctx, &visible, "question:t1", None).unwrap();
    committed.wait();
    worker.join().unwrap();
    assert!(recorder.messages().is_empty());
    let store: Value = fsutil::read_json(&ctx.pacer_home.join("state/attention.json")).unwrap();
    assert_eq!(
        store["question:t1"]["dismissedSince"],
        store["question:t1"]["since"]
    );
}

#[test]
fn partial_facts_prune_only_listed_tasks_and_preserve_other_domains() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = Ctx::with(
        dir.path().into(),
        dir.path().join("pacer"),
        Default::default(),
        1000.0,
    );
    let path = ctx.pacer_home.join("state/attention.json");
    let store = json!({
        "failed:covered":{"since":1,"dismissedSince":1},
        "failed:outside":{"since":2,"snoozedUntil":4600},
        "discovery:covered":{"since":3,"dismissedSince":3},
        "canvas_delivery:project/base":{"since":4,"snoozedUntil":4600}
    });
    fsutil::write_private(&path, &serde_json::to_vec(&store).unwrap()).unwrap();
    let facts = pacer_read_model::attention::Facts::partial(
        &json!({"tasks":[{"id":"covered","state":"done"}]}),
    );
    let notifier: Arc<dyn Notifier> = Arc::new(RecordingNotifier::new());
    decide_and_notify(&ctx, &facts, &[], &notifier).unwrap();
    let mut expected = store;
    expected.as_object_mut().unwrap().remove("failed:covered");
    let after: Value = fsutil::read_json(&path).unwrap();
    assert_eq!(after, expected);
}

#[test]
fn prompt_wait_dismissal_is_pruned_before_reappearance_in_complete_and_partial_facts() {
    for complete in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let ctx = Ctx::with(
            dir.path().into(),
            dir.path().join("pacer"),
            Default::default(),
            1000.0,
        );
        fsutil::write_private(
            &ctx.pacer_home.join("settings.json"),
            br#"{"notifications":"all"}"#,
        )
        .unwrap();
        let mut model = ReadModel::new();
        let id = "t-20261213-000000-abcd";
        let mut record = task(id, "running", 10.0);
        record["promptWait"] = json!({"text":"Input", "at":10});
        model.store(&ctx).unwrap().insert(&record, ctx.now).unwrap();
        let make_facts = |model: &mut ReadModel, record: &Value| {
            if complete {
                model
                    .attention_facts(&ctx, &json!({}), false, &Value::Null, &|_| false)
                    .unwrap()
            } else {
                pacer_read_model::attention::Facts::partial(&json!({"tasks":[record]}))
            }
        };
        let facts = make_facts(&mut model, &record);
        let visible = apply_attention(&ctx, &facts.derive(ctx.now)).unwrap();
        let key = format!("prompt_wait:{id}");
        assert!(visible.iter().any(|i| i["id"] == key));
        change_attention(&ctx, &visible, &key, None).unwrap();
        record["promptWait"] = Value::Null;
        model
            .store(&ctx)
            .unwrap()
            .update(id, 1, ctx.now, |t| t["promptWait"] = Value::Null)
            .unwrap();
        let recorder = Arc::new(RecordingNotifier::new());
        let notifier: Arc<dyn Notifier> = recorder.clone();
        decide_and_notify(&ctx, &make_facts(&mut model, &record), &[], &notifier).unwrap();
        let stored: Value =
            fsutil::read_json(&ctx.pacer_home.join("state/attention.json")).unwrap();
        assert!(stored.get(&key).is_none(), "complete={complete}: {stored}");
        // Keep the same timestamp: clearing the generation, not a new timestamp, must reset dismissal.
        record["promptWait"] = json!({"text":"New input", "at":10});
        model
            .store(&ctx)
            .unwrap()
            .update(id, 2, ctx.now, |t| {
                t["promptWait"] = record["promptWait"].clone()
            })
            .unwrap();
        decide_and_notify(&ctx, &make_facts(&mut model, &record), &[], &notifier).unwrap();
        assert_eq!(recorder.messages().len(), 1, "complete={complete}");
    }
}

#[test]
fn workflow_question_precedence_survives_reconciliation_and_delivery() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = Ctx::with(
        dir.path().into(),
        dir.path().join("pacer"),
        Default::default(),
        1000.0,
    );
    let mut model = ReadModel::new();
    model.store(&ctx).unwrap().connection().unwrap().execute_batch(
        "CREATE TABLE workflow_runs(id TEXT PRIMARY KEY,workflow TEXT,version INTEGER,repo TEXT,brief TEXT,title TEXT,status TEXT,reason TEXT,loops TEXT,rev INTEGER,created_at REAL,updated_at REAL,priority TEXT,origin TEXT,letter TEXT);
         CREATE TABLE workflow_questions(id TEXT PRIMARY KEY,run_id TEXT,step_id TEXT,attempt INTEGER,branch TEXT,asker_task_id TEXT,asker_kind TEXT,text TEXT,answer_type TEXT,options TEXT,recommended TEXT,blocks TEXT,artifact TEXT,answerer TEXT,chain TEXT,suggested TEXT,answer TEXT,answered_by TEXT,status TEXT,rev INTEGER,created_at REAL,answered_at REAL);
         INSERT INTO workflow_runs VALUES('run_testxxxx','test',1,'/tmp/fixture','B','Ship','running',NULL,'{}',1,10,10,'normal','human','A');
         INSERT INTO workflow_questions VALUES('q_a','run_testxxxx','build',1,NULL,NULL,'executor','Branch question','yes_no',NULL,NULL,'branch',NULL,'person','[]',NULL,NULL,NULL,'open',1,10,NULL);
         INSERT INTO workflow_questions VALUES('q_z','run_testxxxx','build',1,NULL,NULL,'executor','Run question','yes_no',NULL,NULL,'step',NULL,'person','[]',NULL,NULL,NULL,'open',1,10,NULL);").unwrap();
    let facts = model
        .attention_facts(&ctx, &json!({}), false, &Value::Null, &|_| false)
        .unwrap();
    let expected = vec![json!("question:q_z"), json!("question:q_a")];
    let ids = |items: &[Value]| items.iter().map(|i| i["id"].clone()).collect::<Vec<_>>();
    assert_eq!(ids(&facts.derive(ctx.now)), expected);
    let visible = apply_attention(&ctx, &facts.derive(ctx.now)).unwrap();
    assert_eq!(
        ids(&visible),
        expected,
        "reconciliation reordered workflow questions"
    );
    let recorder = Arc::new(RecordingNotifier::new());
    let notifier: Arc<dyn Notifier> = recorder.clone();
    decide_and_notify(&ctx, &facts, &[], &notifier).unwrap();
    let bodies: Vec<_> = recorder
        .messages()
        .iter()
        .map(|m| m.title.clone())
        .collect();
    assert_eq!(bodies, vec!["Run question", "Branch question"]);
    let ledger = std::fs::read_to_string(ctx.pacer_home.join("state/notified.json")).unwrap();
    assert!(ledger.find("question:q_z:").unwrap() < ledger.find("question:q_a:").unwrap());
}
