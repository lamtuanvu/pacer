#![allow(clippy::unwrap_used, clippy::expect_used)]
use super::*;

#[test]
fn a_progress_write_only_stamps_its_own_running_attempt() {
    let running = json!({"state": "running", "run": {"attempt": 2}});
    assert!(is_this_attempt(&running, 2));
    // The next attempt, or a finished task: a late write changes nothing.
    assert!(!is_this_attempt(&running, 1));
    let done = json!({"state": "done", "run": {"attempt": 2}});
    assert!(!is_this_attempt(&done, 2));
    let queued = json!({"state": "queued"});
    assert!(!is_this_attempt(&queued, 1));
}

#[test]
fn a_confirmed_stop_closes_the_receipt_without_replacing_a_real_one() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir().unwrap();
    let killed = tmp.path().join("killed");
    std::fs::create_dir(&killed).unwrap();
    close_receipt(&killed);
    assert_eq!(std::fs::read_to_string(killed.join("exit")).unwrap(), "137");
    let mode = std::fs::metadata(killed.join("exit"))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600);
    // Atomic: the temporary file the receipt was linked from is gone.
    let names: Vec<String> = std::fs::read_dir(&killed)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names, vec!["exit".to_owned()]);
    let finished = tmp.path().join("finished");
    std::fs::create_dir(&finished).unwrap();
    std::fs::write(finished.join("exit"), "0").unwrap();
    close_receipt(&finished);
    assert_eq!(std::fs::read_to_string(finished.join("exit")).unwrap(), "0");
    // A run directory that is gone stays gone.
    close_receipt(&tmp.path().join("archived"));
    assert!(!tmp.path().join("archived").exists());
}

mod questions {
    use super::super::*;
    use crate::attempt::{AttemptConfig, AttemptRunner};
    use crate::drain::{DrainHost, Resolve};
    use pacer_exec::driver::RequestId;
    use pacer_foundation::api::CoreError;
    use pacer_lifecycle::{AdmissionError, policy::PolicyGate};
    use pacer_routing::machine::Signals;

    const ID: &str = "t-20261223-120000-abcd";

    struct NoHost;
    impl DrainHost for NoHost {
        fn strategy(&self) -> Result<Value, AdmissionError> {
            unreachable!()
        }
        fn projects(&self) -> Result<Value, AdmissionError> {
            unreachable!()
        }
        fn providers(&self, _: &Ctx, _: &Value) -> Result<Vec<Value>, CoreError> {
            unreachable!()
        }
        fn resolve_repo(&self, _: &Ctx, _: &str, _: &Value) -> Result<Value, CoreError> {
            unreachable!()
        }
        fn executor_exclusion(&self, _: &Ctx, _: &Value, _: &str) -> Option<String> {
            unreachable!()
        }
        fn machine_signals(&self) -> Signals {
            unreachable!()
        }
        fn policy(&self) -> PolicyGate {
            unreachable!()
        }
        fn dispatch(&self, _: &Ctx, _: &Resolve<'_>) -> Result<Value, CoreError> {
            unreachable!()
        }
    }

    struct World {
        dir: tempfile::TempDir,
        runner: AttemptRunner,
        ready: Ready,
        seen: Seen,
        since: Option<Instant>,
    }

    impl World {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let home = dir.path().to_path_buf();
            let run = home.join("runs/1");
            std::fs::create_dir_all(&run).unwrap();
            let task = json!({"id": ID, "rev": 1, "state": "running", "createdAt": 1, "attempts": [],
                "brief": {"goal": "g", "repo": "/r"}, "run": {"attempt": 1, "dir": run}});
            pacer_store::TaskStore::open(&home)
                .unwrap()
                .insert(&task, 1.0)
                .unwrap();
            let runner = AttemptRunner::new(
                home,
                AttemptConfig::new("/nonexistent/pacer".into()),
                std::sync::Arc::new(NoHost),
                pacer_exec::login_env::LoginEnv::new(),
            );
            let ready = Ready {
                id: ID.into(),
                attempt: 1,
                dir: run,
                executor: "claude-code".into(),
                agent: "claude-code".into(),
                driver: "claude".into(),
                model: None,
                account: String::new(),
                workdir: "/r".into(),
                mode: pacer_repos::Mode::Current,
                started_at: 1.0,
                pid: 0,
                timeout_s: 60.0,
                terminal: None,
            };
            Self {
                dir,
                runner,
                ready,
                seen: Seen::default(),
                since: None,
            }
        }
        fn event(&mut self, event: AgentEvent, at: f64) {
            handle(
                self.runner.inner(),
                &self.ready,
                &event,
                &mut self.seen,
                &mut self.since,
                at,
            );
        }
        fn asks(&mut self, id: &str, text: &str, at: f64) {
            let (id, summary) = (RequestId(json!(id)), text.to_owned());
            let kind = RequestKind::Question;
            self.event(AgentEvent::Request { id, kind, summary }, at);
        }
        fn resolved(&mut self, id: &str) {
            let id = RequestId(json!(id));
            self.event(AgentEvent::RequestResolved { id }, 9.0);
        }
        fn shown(&self) -> Value {
            let mut store = pacer_store::TaskStore::open(self.dir.path()).unwrap();
            store.read(ID).unwrap().unwrap()["question"].clone()
        }
        /// An answer the tracker delivered.
        fn gave(&self, key: &str, text: &str, at: f64) {
            let put = |suffix: &str, body: Value| {
                let file = self.ready.dir.join(format!("answer.{key}.{suffix}"));
                std::fs::write(file, body.to_string()).unwrap();
            };
            put("taken", json!({"request": key, "text": text, "at": at}));
            put("result", json!({"ok": true}));
        }
    }

    #[test]
    fn the_task_shows_a_question_that_is_still_open() {
        let mut w = World::new();
        w.asks("a", "First?", 2.0);
        w.asks("b", "Second?", 3.0);
        assert_eq!(w.shown(), json!({"text": "Second?", "at": 3.0}));
        w.gave("b", "yes", 4.0);
        w.resolved("b");
        assert_eq!(
            w.shown(),
            json!({"text": "First?", "at": 2.0, "lastAnswer": "yes"})
        );
        assert!(w.since.is_some(), "the task still waits for a person");
        // Answered the other way round, the one shown stays.
        w.asks("c", "Third?", 5.0);
        w.resolved("a");
        assert_eq!(w.shown()["text"], "Third?");
        w.resolved("c");
        assert!(w.shown().is_null());
        assert!(w.since.is_none());
    }

    #[test]
    fn a_replay_keeps_what_the_record_holds_and_twins_are_two_questions() {
        let mut w = World::new();
        w.asks("a", "Go on?", 2.0);
        let answer = |t: &mut Value| {
            t["question"]["answer"] = json!("kept");
            Ok(())
        };
        let mut store = pacer_store::TaskStore::open(w.dir.path()).unwrap();
        store.update_current(ID, 3.0, answer).unwrap();
        // A restarted service reads the same line again.
        w.seen = Seen::default();
        w.asks("a", "Go on?", 2.0);
        assert_eq!(w.shown()["answer"], "kept");
        // The same words asked beside it: the first stays shown until it is answered.
        w.asks("b", "Go on?", 4.0);
        assert_eq!(w.shown()["at"], 2.0);
        w.resolved("a");
        assert_eq!(w.shown(), json!({"text": "Go on?", "at": 4.0}));
        w.resolved("b");
        // Left over from an earlier run, the same words do not lend the new question their time.
        let old = |t: &mut Value| {
            t["question"] = json!({"text": "Go on?", "at": 1.0});
            Ok(())
        };
        store.update_current(ID, 5.0, old).unwrap();
        w.asks("c", "Go on?", 6.0);
        assert_eq!(w.shown()["at"], 6.0);
    }

    #[test]
    fn a_permission_request_leaves_a_question_alone() {
        let mut w = World::new();
        let ask = |t: &mut Value| {
            t["question"] = json!({"text": "asked with pacer ask", "at": 1.0});
            Ok(())
        };
        let mut store = pacer_store::TaskStore::open(w.dir.path()).unwrap();
        store.update_current(ID, 2.0, ask).unwrap();
        let (id, summary) = (RequestId(json!("p")), "Bash".to_owned());
        let kind = RequestKind::Permission;
        w.event(AgentEvent::Request { id, kind, summary }, 3.0);
        w.resolved("p");
        assert_eq!(w.shown()["text"], "asked with pacer ask");
    }
}
