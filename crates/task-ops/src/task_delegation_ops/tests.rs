#![allow(clippy::unwrap_used)]
use super::*;
use std::collections::HashMap;
use tempfile::{TempDir, tempdir};

const MISSING: &str = "t-20261119-000000-abcd";

fn ctx_with(env: &[(&str, &str)]) -> (TempDir, Ctx) {
    let dir = tempdir().unwrap();
    let home = dir.path().to_path_buf();
    let pacer_home = home.join(".pacer");
    std::fs::create_dir_all(pacer_home.join("state")).unwrap();
    let env: HashMap<String, String> = env
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect();
    let ctx = Ctx::with(home, pacer_home, env, 10.0);
    (dir, ctx)
}

fn message(ctx: &Ctx, op: &str, params: Value) -> String {
    admit(ctx, op, &params).unwrap_err().message
}

fn insert(ctx: &Ctx, id: &str, patch: Value) {
    let mut store = TaskStore::open(&ctx.pacer_home).unwrap();
    let mut task = json!({
        "id": id, "rev": 1, "brief": {"goal": "g", "repo": "/r"}, "state": "running",
        "createdAt": 1.0, "attempts": [], "timeoutS": 60, "requestedExecutor": null,
    });
    for (key, value) in patch.as_object().unwrap() {
        task[key] = value.clone();
    }
    store.insert(&task, 1.0).unwrap();
}

#[test]
fn the_enforcement_identity_is_refused_before_the_params() {
    let (_dir, ctx) = ctx_with(&[("PACER_ENFORCEMENT_TOKEN", "pet_x")]);
    for op in DELEGATION_OPS {
        assert_eq!(
            message(&ctx, op, json!("not an object")),
            "Enforcement identity only reports a native child denial"
        );
    }
}

#[test]
fn grant_holders_stay_with_core() {
    for name in ["PACER_ASSISTANT_GRANT", "PACER_WORK_GRANT"] {
        let (_dir, ctx) = ctx_with(&[(name, "g")]);
        for op in DELEGATION_OPS {
            assert_eq!(admit(&ctx, op, &json!({})).unwrap(), Admission::Core);
        }
    }
}

#[test]
fn issues_follow_schema_key_order() {
    let (_dir, ctx) = ctx_with(&[]);
    assert_eq!(
        message(&ctx, "task.delegate", json!({})),
        "goal: Invalid input: expected string, received undefined; \
         repo: Invalid input: expected string, received undefined"
    );
    assert_eq!(
        message(
            &ctx,
            "task.delegate",
            json!({"grant": 1, "goal": "", "repo": "r", "title": "   ", "difficulty": "hard"})
        ),
        "difficulty: Invalid option: expected one of \"simple\"|\"standard\"|\"complex\"; \
         title: Too small: expected string to have >=1 characters; \
         goal: Too small: expected string to have >=1 characters; \
         grant: Invalid input: expected boolean, received number"
    );
    assert_eq!(
        message(&ctx, "task.retry_all", json!({"ids": [1, ""]})),
        "ids.0: Invalid input: expected string, received number; \
         ids.1: Too small: expected string to have >=1 characters"
    );
    assert_eq!(
        message(&ctx, "doctor.fix.delegate", json!({"check": ""})),
        "check: Too small: expected string to have >=1 characters; \
         scope: Invalid option: expected one of \"fix\"|\"investigate\""
    );
    assert_eq!(
        message(&ctx, "task.retry", json!([1])),
        "params: Invalid input: expected object, received array"
    );
}

/// `z.number().int().positive()`: a fraction stops the checks after it, so a negative fraction
/// reports only "expected int", and a huge negative number reports the range and the sign.
#[test]
fn expect_rev_reports_the_zod_issues_of_an_int_positive() {
    let (_dir, ctx) = ctx_with(&[]);
    let id = "t-20261119-000000-abcd";
    for (value, want) in [
        (
            json!(-1.5),
            "expect_rev: Invalid input: expected int, received number",
        ),
        (
            json!(1.5),
            "expect_rev: Invalid input: expected int, received number",
        ),
        (json!(0), "expect_rev: Too small: expected number to be >0"),
        (json!(-2), "expect_rev: Too small: expected number to be >0"),
        (
            json!(-1e300),
            "expect_rev: Too small: expected int to be >=-9007199254740991; expect_rev: Too small: expected number to be >0",
        ),
        (
            json!(1e300),
            "expect_rev: Too big: expected int to be <=9007199254740991",
        ),
    ] {
        assert_eq!(
            message(&ctx, "task.retry", json!({"id": id, "expect_rev": value})),
            want,
            "{value}"
        );
    }
}

#[test]
fn inputs_core_used_to_validate_are_answered_natively() {
    let (_dir, ctx) = ctx_with(&[]);
    for (op, params) in [
        ("task.delegate", json!({"base": "main"})),
        ("task.delegate", json!({"messaging": 1})),
        ("task.delegate", json!({"goal": "", "timeout_min": 1.5})),
        ("task.answer", json!({"id": "", "expect_rev": 1e300})),
        (
            "task.retry",
            json!({"id": "", "expect_rev": 9_007_199_254_740_993_u64}),
        ),
    ] {
        assert!(
            !matches!(admit(&ctx, op, &params), Ok(Admission::Core)),
            "{op} {params}"
        );
    }
}

#[test]
fn executors_cannot_delegate_onward() {
    let (_dir, ctx) = ctx_with(&[("PACER_ROLE", "executor")]);
    for (op, params) in [
        ("task.delegate", json!({"goal": "g", "repo": "/r"})),
        ("task.retry", json!({"id": MISSING})),
        ("task.retry_all", json!({"ids": [MISSING]})),
        ("doctor.fix.delegate", json!({"check": "c", "scope": "fix"})),
    ] {
        assert_eq!(message(&ctx, op, params), EXECUTOR_DELEGATE_ERROR);
    }
    assert_eq!(
        message(&ctx, "task.answer", json!({"id": MISSING, "text": "a"})),
        "executors cannot delegate onward"
    );
}

#[test]
fn missing_and_malformed_ids_are_answered_natively() {
    let (_dir, ctx) = ctx_with(&[]);
    assert_eq!(
        message(&ctx, "task.retry", json!({"id": "nope"})),
        "unknown task nope"
    );
    assert_eq!(
        message(&ctx, "task.answer", json!({"id": "nope", "text": "a"})),
        "unknown task nope"
    );
    // A well-formed but missing id is answered natively too, never handed to Core.
    for (op, params) in [
        ("task.retry", json!({"id": MISSING})),
        ("task.answer", json!({"id": MISSING, "text": "a"})),
    ] {
        assert_eq!(message(&ctx, op, params), format!("unknown task {MISSING}"));
    }
    assert!(!matches!(
        admit(&ctx, "task.retry_all", &json!({"ids": ["nope", MISSING]})),
        Ok(Admission::Core)
    ));
    assert_eq!(
        admit(&ctx, "task.retry_all", &json!({"ids": ["b", "a", "b"]})).unwrap(),
        Admission::Native(json!({"retried": [], "skipped": [
            {"id": "b", "reason": "unknown task b"},
            {"id": "a", "reason": "unknown task a"},
        ]}))
    );
}

#[test]
fn managed_work_is_answered_natively() {
    let (_dir, ctx) = ctx_with(&[("PACER_ROLE", "executor")]);
    let mut store = TaskStore::open(&ctx.pacer_home).unwrap();
    store
        .connection()
        .unwrap()
        .execute_batch(
            "CREATE TABLE work_nodes(task_id TEXT PRIMARY KEY, parent_id TEXT, root_id TEXT NOT NULL,
               depth INTEGER NOT NULL, options TEXT NOT NULL, dependencies TEXT NOT NULL DEFAULT '[]');
             INSERT INTO work_nodes VALUES('t-20261119-000000-abcd',NULL,'t-20261119-000000-abcd',0,'{}','[]');",
        )
        .unwrap();
    assert!(!matches!(
        admit(&ctx, "task.answer", &json!({"id": MISSING, "text": "a"})),
        Ok(Admission::Core)
    ));
}

#[test]
fn an_answer_longer_than_its_utf16_limit_is_refused() {
    let (_dir, ctx) = ctx_with(&[]);
    assert_eq!(
        message(
            &ctx,
            "task.answer",
            json!({"id": MISSING, "text": "😀".repeat(1001)})
        ),
        "answer must contain 1–2000 characters"
    );
}

#[test]
fn ask_is_for_the_asking_executor_of_a_running_task() {
    let (_dir, planner) = ctx_with(&[]);
    assert_eq!(
        message(&planner, "task.ask", json!({"id": MISSING, "text": "q"})),
        "pacer ask works only inside a delegated task"
    );
    let (_dir, ctx) = ctx_with(&[("PACER_ROLE", "executor"), ("PACER_TASK_ID", MISSING)]);
    assert_eq!(
        message(&ctx, "task.ask", json!({"id": MISSING, "text": "q"})),
        format!("unknown task {MISSING}")
    );
    insert(&ctx, MISSING, json!({"question": {"text": "q", "at": 1.0}}));
    assert_eq!(
        message(&ctx, "task.ask", json!({"id": MISSING, "text": "q"})),
        "already asked; stop and wait for the answer"
    );
}

#[test]
fn ask_admits_a_running_task_and_refuses_a_settled_one() {
    let running = "t-20261119-000000-aaaa";
    let (_dir, ctx) = ctx_with(&[("PACER_ROLE", "executor"), ("PACER_TASK_ID", running)]);
    insert(&ctx, running, json!({}));
    assert!(matches!(
        admit(&ctx, "task.ask", &json!({"id": running, "text": "q"})),
        Ok(Admission::Native(_))
    ));
    let settled = "t-20261119-000000-bbbb";
    let (_dir, ctx) = ctx_with(&[("PACER_ROLE", "executor"), ("PACER_TASK_ID", settled)]);
    insert(&ctx, settled, json!({"state": "done"}));
    assert_eq!(
        message(&ctx, "task.ask", json!({"id": settled, "text": "q"})),
        "task is not running"
    );
}

const CHILD: &str = "t-20261119-000000-cccc";

/// Settled strict work `id` of `origin`, under `parent` when given.
fn managed(ctx: &Ctx, id: &str, parent: Option<&str>, patch: Value) {
    let mut state = pacer_lifecycle::AdmissionState::open(&ctx.pacer_home).unwrap();
    let task = json!({
        "id": id, "rev": 1, "brief": {"goal": "g", "repo": "/r"}, "state": "queued",
        "createdAt": 1.0, "attempts": [], "timeoutS": 60, "requestedExecutor": null,
    });
    let options = json!({"delegationEnforcement": "strict", "allowDelegation": true});
    state.create(&task, Some(&options), parent, 1.0).unwrap();
    for patch in [json!({"state": "running"}), patch] {
        let write = |t: &mut Value| {
            for (key, value) in patch.as_object().unwrap() {
                t[key] = value.clone();
            }
            Ok(())
        };
        state.tasks.update_current(id, 2.0, write).unwrap();
    }
}

fn store_task(ctx: &Ctx, id: &str) -> Value {
    let mut store = TaskStore::open(&ctx.pacer_home).unwrap();
    store.read(id).unwrap().unwrap()
}

fn tasks(ctx: &Ctx) -> i64 {
    let mut store = TaskStore::open(&ctx.pacer_home).unwrap();
    let db = store.connection().unwrap();
    db.query_row("SELECT count(*) FROM tasks", [], |r| r.get(0))
        .unwrap()
}

fn strict_node(ctx: &Ctx, id: &str) -> bool {
    let mut state = pacer_lifecycle::AdmissionState::open(&ctx.pacer_home).unwrap();
    state
        .work(id)
        .unwrap()
        .is_some_and(|work| work["options"]["delegationEnforcement"] == "strict")
}

fn native(ctx: &Ctx, op: &str, params: Value) -> Value {
    match admit(ctx, op, &params).unwrap() {
        Admission::Native(reply) => reply,
        Admission::Core => panic!("{op} went to the core"),
    }
}

#[test]
fn a_retry_names_the_new_task_as_typescript_does_with_or_without_a_title() {
    let long = "Rewrite the parser so that every nested bracket is closed before the end";
    for (title, want) in [
        (Value::Null, "Fix the login page"),
        (json!("  "), "Fix the login page"),
        (json!("Mine"), "Mine"),
        (
            json!(long),
            "Rewrite the parser so that every nested bracket is closed…",
        ),
    ] {
        let (dir, ctx) = ctx_with(&[]);
        let repo = dir.path().join("repo");
        std::fs::create_dir(&repo).unwrap();
        let init = std::process::Command::new("git")
            .args(["init", "-q"])
            .arg(&repo)
            .status();
        assert!(init.unwrap().success());
        let strategy = "planner: claude-code\naccounts:\n  claude: {kind: claude}\n  codex: {kind: codex}\nrunners:\n  codex: {}\n";
        std::fs::write(ctx.pacer_home.join("strategy.yaml"), strategy).unwrap();
        let brief = json!({"goal": "Fix the login page. It is broken.", "repo": repo});
        let mut task = json!({"state": "failed", "brief": brief});
        if !title.is_null() {
            task["title"] = title;
        }
        insert(&ctx, MISSING, task);
        let reply = native(&ctx, "task.retry", json!({"id": MISSING}));
        let next = reply["retry"]["task_id"].as_str().unwrap();
        assert_eq!(store_task(&ctx, next)["title"], want);
    }
}

#[test]
fn a_persons_managed_root_retries_in_place_and_stays_strict() {
    for op in ["task.retry", "task.retry_all"] {
        let (_dir, ctx) = ctx_with(&[]);
        managed(
            &ctx,
            MISSING,
            None,
            json!({"origin": "human", "state": "failed"}),
        );
        let rev = store_task(&ctx, MISSING)["rev"].clone();
        let reply = if op == "task.retry" {
            native(&ctx, op, json!({"id": MISSING, "expect_rev": rev}))
        } else {
            native(&ctx, op, json!({"ids": [MISSING]}))["retried"][0].clone()
        };
        assert_eq!(reply["retry"]["task_id"], MISSING, "{reply}");
        assert_eq!(reply["of"], reply["retry"]);
        assert_eq!(store_task(&ctx, MISSING)["state"], "queued");
        assert!(strict_node(&ctx, MISSING), "the policy is kept");
        assert_eq!(tasks(&ctx), 1, "no plain copy was made");
        if op == "task.retry" {
            // The same click again is the same request.
            let again = native(&ctx, op, json!({"id": MISSING, "expect_rev": rev}));
            assert_eq!(again["retry"]["task_id"], MISSING);
        }
        let again = native(&ctx, "task.retry_all", json!({"ids": [MISSING]}));
        assert_eq!(again["skipped"][0]["reason"], "retry already running");
    }
}

#[test]
fn other_managed_work_is_not_retried_as_a_task() {
    let (_dir, ctx) = ctx_with(&[]);
    managed(&ctx, MISSING, None, json!({"origin": "external:local"}));
    // A child, even one that carries a human origin.
    managed(
        &ctx,
        CHILD,
        Some(MISSING),
        json!({"origin": "human", "state": "failed"}),
    );
    // Only a running parent takes a child, so the root settles after it.
    let mut store = TaskStore::open(&ctx.pacer_home).unwrap();
    let settle = |t: &mut Value| {
        t["state"] = json!("failed");
        Ok(())
    };
    store.update_current(MISSING, 3.0, settle).unwrap();
    for id in [MISSING, CHILD] {
        assert_eq!(
            message(&ctx, "task.retry", json!({"id": id})),
            "Use dispatch.retry with a requestId and revision for managed work"
        );
        let all = native(&ctx, "task.retry_all", json!({"ids": [id]}));
        assert_eq!(
            all["skipped"][0]["reason"],
            "Use dispatch.submit for a new work root; task.retry does not preserve delegation policy"
        );
        assert_eq!(store_task(&ctx, id)["state"], "failed");
    }
    assert_eq!(tasks(&ctx), 2);
}

#[test]
fn an_executor_neither_retries_nor_answers_a_persons_managed_root() {
    let (_dir, ctx) = ctx_with(&[("PACER_ROLE", "executor")]);
    let patch = json!({"origin": "human", "state": "needs_input", "harnessSession": "s-1",
        "requestedExecutor": "codex", "question": {"text": "which?"}});
    managed(&ctx, MISSING, None, patch);
    let before = store_task(&ctx, MISSING);
    for (op, params, want) in [
        (
            "task.retry",
            json!({"id": MISSING}),
            EXECUTOR_DELEGATE_ERROR,
        ),
        (
            "task.retry_all",
            json!({"ids": [MISSING]}),
            EXECUTOR_DELEGATE_ERROR,
        ),
        (
            "task.answer",
            json!({"id": MISSING, "text": "a"}),
            "executors cannot delegate onward",
        ),
    ] {
        assert_eq!(message(&ctx, op, params), want);
    }
    assert_eq!(store_task(&ctx, MISSING), before, "nothing was written");
}

#[test]
fn an_answer_to_managed_work_never_becomes_a_plain_retry() {
    let (_dir, ctx) = ctx_with(&[]);
    let patch = json!({"origin": "human", "state": "needs_input", "question": {"text": "which?"}});
    managed(&ctx, MISSING, None, patch);
    let params = json!({"id": MISSING, "text": "that one"});
    // No session: the client answers through `dispatch.answer`.
    assert_eq!(
        message(&ctx, "task.answer", params.clone()),
        "Use dispatch.answer with a requestId and revision for managed work"
    );
    // A session whose executor cannot take work now (none is configured here).
    let mut store = TaskStore::open(&ctx.pacer_home).unwrap();
    store
        .update_current(MISSING, 2.0, |t| {
            t["harnessSession"] = json!("s-1");
            t["requestedExecutor"] = json!("codex");
            Ok(())
        })
        .unwrap();
    assert_eq!(
        message(&ctx, "task.answer", params),
        "The work could not continue its session; use dispatch.answer with a requestId and revision"
    );
    assert_eq!(store_task(&ctx, MISSING)["state"], "needs_input");
    assert_eq!(tasks(&ctx), 1);
}

/// The admission goldens with a `messaging` override (written from the TypeScript schemas), at the
/// layer that checks it: `task.delegate` refuses an override, or the brief parser below it refuses
/// the rest of the row, exactly where TypeScript refused the row.
#[test]
fn every_messaging_golden_is_refused_or_accepted_as_typescript_does() {
    let (_dir, ctx) = ctx_with(&[]);
    let (mut by_override, mut by_brief, mut accepted) = (0, 0, 0);
    for file in [
        include_str!("../../../../test/fixtures/task-admission/brief-goldens.json"),
        include_str!("../../../../test/fixtures/task-admission/numeric-goldens.json"),
        include_str!("../../../../test/fixtures/task-admission/string-length-goldens.json"),
    ] {
        for row in serde_json::from_str::<Vec<Value>>(file).unwrap() {
            let Some(messaging) = row["raw"].get("messaging") else {
                continue;
            };
            // The repository does not exist, so a good override is refused for that instead.
            let params = json!({"goal": "work", "repo": "/nonexistent", "messaging": messaging});
            let refusal = admit(&ctx, "task.delegate", &params).unwrap_err();
            let here = refusal.message.contains("messaging");
            if here {
                assert_eq!(refusal.code, Code::InvalidInput, "{}", row["id"]);
            }
            let below = pacer_lifecycle::parse_delegate_brief(&row["raw"], "/r").is_err();
            let refused = row.get("error").is_some() || row["accept"] == false;
            assert_eq!(here || below, refused, "{}: {}", row["id"], refusal.message);
            match (here, below) {
                (true, _) => by_override += 1,
                (_, true) => by_brief += 1,
                _ => accepted += 1,
            }
        }
    }
    assert_eq!((by_override, by_brief, accepted), (69, 8, 48));
}

type Hook = Box<dyn FnOnce()>;
type Repeated = Box<dyn FnMut()>;
thread_local! {
    static BEFORE_SAVE: std::cell::RefCell<Option<Repeated>> = const { std::cell::RefCell::new(None) };
    static BEFORE_CLEAN_LOCKS: std::cell::RefCell<Option<Hook>> = const { std::cell::RefCell::new(None) };
}

/// Runs what a test puts between a retry's first look at its task and its clean locks: the point
/// where a retry waits for a clean-up that is already at work.
pub(super) fn before_clean_locks() {
    if let Some(hook) = BEFORE_CLEAN_LOCKS.with(|slot| slot.borrow_mut().take()) {
        hook();
    }
}

fn while_a_retry_waits(hook: impl FnOnce() + 'static) {
    BEFORE_CLEAN_LOCKS.with(|slot| *slot.borrow_mut() = Some(Box::new(hook)));
}

fn git(dir: &std::path::Path, args: &[&str]) -> String {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.email=t@example.test", "-c", "user.name=t"])
        .args(args)
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "git {args:?}: {stderr}");
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

/// A stopped task whose own worktree holds one commit (`work.txt`), as its run left it.
struct Stopped {
    _dir: TempDir,
    ctx: Ctx,
    repo: std::path::PathBuf,
    tree: std::path::PathBuf,
}

impl Stopped {
    fn new(patch: Value) -> Self {
        let (dir, ctx) = ctx_with(&[]);
        let repo = dir.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("a.txt"), "one\n").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-q", "-m", "init"]);
        let info = pacer_repos::RepoInfo {
            top: repo.to_string_lossy().into_owned(),
            sub: String::new(),
        };
        let tree = pacer_repos::create_task_worktree(&ctx.pacer_home, &info, MISSING, "HEAD")
            .unwrap()
            .path;
        std::fs::write(tree.join("work.txt"), "work\n").unwrap();
        git(&tree, &["add", "."]);
        git(&tree, &["commit", "-q", "-m", "work"]);
        std::fs::write(
            ctx.pacer_home.join("strategy.yaml"),
            "planner: claude-code\naccounts:\n  claude: {kind: claude}\n  codex: {kind: codex}\nrunners:\n  claude-code: {}\n  codex: {}\n",
        )
        .unwrap();
        let mut task = json!({
            "title": "T", "brief": {"goal": "g", "repo": repo}, "state": "stopped", "settledAt": 5.0,
            "worktree": tree, "baseBranch": "main", "baseSha": git(&repo, &["rev-parse", "HEAD"]),
            "run": {"mode": "new", "workdir": tree, "executor": "codex"},
        });
        for (key, value) in patch.as_object().unwrap() {
            task[key] = value.clone();
        }
        insert(&ctx, MISSING, task);
        Self {
            _dir: dir,
            ctx,
            repo,
            tree,
        }
    }

    /// The real clean-up of a settled task runs to its end while the next retry waits for it.
    fn cleaned_while_a_retry_waits(&self, removes: bool) {
        let (ctx, tree) = (self.ctx.clone(), self.tree.clone());
        while_a_retry_waits(move || {
            assert!(tree.exists());
            pacer_cleanup::settle::auto_settle_task(&ctx, MISSING, None, true);
            assert_eq!(tree.exists(), !removes, "what the clean-up did");
        });
    }

    fn retry(&self) -> Value {
        let reply = native(&self.ctx, "task.retry", json!({"id": MISSING}));
        assert!(
            BEFORE_CLEAN_LOCKS.with(|slot| slot.borrow().is_none()),
            "the clean-up never ran"
        );
        self.linked(&reply["retry"])
    }

    fn linked(&self, retry: &Value) -> Value {
        let id = retry["task_id"].as_str().or(retry["id"].as_str()).unwrap();
        assert_eq!(store_task(&self.ctx, MISSING)["retriedBy"], id);
        store_task(&self.ctx, id)
    }

    /// The retry runs in the first run's checkout, on its branch, with its commit.
    fn continues_the_work(&self, retry: &Value) {
        assert_eq!(retry["worktree"], json!(self.tree), "{retry}");
        assert_eq!(
            git(&self.tree, &["rev-parse", "--abbrev-ref", "HEAD"]),
            format!("pacer/{MISSING}")
        );
        let work = std::fs::read_to_string(self.tree.join("work.txt"));
        assert_eq!(work.unwrap(), "work\n");
    }
}

#[test]
fn a_retry_that_waited_for_a_clean_up_restores_the_checkout_it_removed() {
    let task = Stopped::new(json!({}));
    task.cleaned_while_a_retry_waits(true);
    let retry = task.retry();
    task.continues_the_work(&retry);
    assert!(retry["placement"].get("reason").is_none(), "{retry}");
    // The linked retry now holds the checkout: another clean-up leaves it.
    pacer_cleanup::settle::auto_settle_task(&task.ctx, MISSING, None, true);
    assert!(task.tree.exists());
}

#[test]
fn retry_all_and_a_sent_back_review_restore_it_too() {
    let task = Stopped::new(json!({}));
    task.cleaned_while_a_retry_waits(true);
    let reply = native(&task.ctx, "task.retry_all", json!({"ids": [MISSING]}));
    assert_eq!(reply["skipped"], json!([]), "{reply}");
    let retry = task.linked(&reply["retried"][0]["retry"]);
    task.continues_the_work(&retry);

    for (note, executor) in [(Some("once more"), None), (None, Some("codex"))] {
        let task = Stopped::new(json!({}));
        task.cleaned_while_a_retry_waits(true);
        let cancel = crate::task_review_native::Cancellation::default();
        let (retry, _) =
            native::retry_with_feedback(&task.ctx, MISSING, None, executor, note, &cancel).unwrap();
        let retry = task.linked(&retry);
        task.continues_the_work(&retry);
        assert_eq!(
            retry["brief"].get("feedback"),
            note.map(|n| json!(n)).as_ref()
        );
    }
}

/// An agent that started in the checkout while the retry waited keeps it: the look at who works
/// there is taken under the locks, after the checkout is chosen, for every kind of retry.
#[test]
fn a_checkout_somebody_took_while_the_retry_waited_is_refused() {
    const OWNED: &str = "Another task owns the retained checkout";
    let cancel = crate::task_review_native::Cancellation::default();
    let retries: [&dyn Fn(&Ctx) -> String; 4] = [
        &|ctx| {
            let error = native::retry_one(ctx, MISSING, None, None, false, None).unwrap_err();
            error.message
        },
        &|ctx| {
            // `retry_all` words every conflict alike, as TypeScript.
            let reply = native(ctx, "task.retry_all", json!({"ids": [MISSING]}));
            assert_eq!(reply["skipped"][0]["reason"], "retry already running");
            OWNED.into()
        },
        &|ctx| {
            let sent = native::retry_with_feedback(ctx, MISSING, None, None, Some("n"), &cancel);
            sent.unwrap_err().message
        },
        &|ctx| {
            let retried =
                native::retry_with_feedback(ctx, MISSING, None, Some("codex"), None, &cancel);
            retried.unwrap_err().message
        },
    ];
    for retry in retries {
        let task = Stopped::new(json!({}));
        let (ctx, tree) = (task.ctx.clone(), task.tree.clone());
        while_a_retry_waits(move || {
            pacer_cleanup::settle::auto_settle_task(&ctx, MISSING, None, true);
            let agent = json!({"id": "a", "task_id": "t-20261119-000009-abcd", "ordinal": 1,
                "executor": "codex", "request": "r", "cwd": tree, "createdAt": 1.0, "rev": 1,
                "attempt": 1, "state": "starting", "attempts": []});
            let mut store = TaskStore::open(&ctx.pacer_home).unwrap();
            let db = store.connection().unwrap();
            db.execute_batch("CREATE TABLE agent_sessions(id TEXT PRIMARY KEY, record TEXT)")
                .unwrap();
            db.execute(
                "INSERT INTO agent_sessions VALUES ('a', ?)",
                [agent.to_string()],
            )
            .unwrap();
        });
        let refused = retry(&task.ctx);
        assert_eq!(refused, OWNED);
        assert_eq!(tasks(&task.ctx), 1);
        assert!(store_task(&task.ctx, MISSING).get("retriedBy").is_none());
        // The commit is where the agent, and a later retry, find it.
        task.continues_the_work(&json!({"worktree": task.tree}));
    }
}

#[test]
fn a_retry_of_a_retry_restores_the_checkout_of_the_task_that_made_it() {
    const NEXT: &str = "t-20261119-000001-abcd";
    let task = Stopped::new(json!({"retriedBy": NEXT}));
    let second = json!({
        "title": "T", "brief": {"goal": "g", "repo": task.repo}, "state": "stopped", "settledAt": 6.0,
        "retryOf": MISSING, "worktree": task.tree,
        "run": {"mode": "new", "workdir": task.tree, "executor": "codex"},
    });
    insert(&task.ctx, NEXT, second);
    let (ctx, tree) = (task.ctx.clone(), task.tree.clone());
    while_a_retry_waits(move || {
        pacer_cleanup::settle::auto_settle_task(&ctx, NEXT, None, true);
        assert!(!tree.exists());
    });
    let reply = native(&task.ctx, "task.retry", json!({"id": NEXT}));
    let id = reply["retry"]["task_id"]
        .as_str()
        .or(reply["retry"]["id"].as_str());
    task.continues_the_work(&store_task(&task.ctx, id.unwrap()));
}

#[test]
fn uncommitted_work_survives_the_clean_up_and_is_what_the_retry_continues() {
    let task = Stopped::new(json!({}));
    std::fs::write(task.tree.join("draft.txt"), "draft\n").unwrap();
    task.cleaned_while_a_retry_waits(false);
    let retry = task.retry();
    task.continues_the_work(&retry);
    let draft = std::fs::read_to_string(task.tree.join("draft.txt"));
    assert_eq!(draft.unwrap(), "draft\n");
}

#[test]
fn a_retry_starts_afresh_only_when_the_branch_is_gone_too() {
    let task = Stopped::new(json!({}));
    let (ctx, repo) = (task.ctx.clone(), task.repo.clone());
    while_a_retry_waits(move || {
        pacer_cleanup::settle::auto_settle_task(&ctx, MISSING, None, true);
        git(&repo, &["branch", "-D", &format!("pacer/{MISSING}")]);
    });
    let retry = task.retry();
    assert!(retry["worktree"].is_null(), "{retry}");
    assert_eq!(retry["placement"]["requested"], "new", "{retry}");
    assert_eq!(
        retry["placement"]["reason"],
        "previous worktree and branch are gone; creating a new worktree"
    );
    assert!(!task.tree.exists());
}

#[test]
fn a_checkout_that_cannot_be_restored_refuses_the_retry_and_changes_nothing() {
    let task = Stopped::new(json!({}));
    let (ctx, repo) = (task.ctx.clone(), task.repo.clone());
    // The branch is checked out elsewhere, so git cannot add the task's checkout again.
    while_a_retry_waits(move || {
        pacer_cleanup::settle::auto_settle_task(&ctx, MISSING, None, true);
        git(&repo, &["checkout", "-q", &format!("pacer/{MISSING}")]);
    });
    let error = admit(&task.ctx, "task.retry", &json!({"id": MISSING})).unwrap_err();
    assert_eq!(error.code, Code::Conflict);
    assert!(
        error.message.starts_with("cannot restore task worktree: "),
        "{}",
        error.message
    );
    assert!(store_task(&task.ctx, MISSING)["retriedBy"].is_null());
    assert_eq!(tasks(&task.ctx), 1);
}

/// A run whose branch is `main`, for a home that has the marker file; no run anywhere else.
struct MarkedRun;
impl crate::workflow_step_ops::RunReview for MarkedRun {
    fn retry_base(&self, ctx: &Ctx, _: &str) -> Result<Option<String>, CoreError> {
        Ok(ctx.pacer_home.join("run").exists().then(|| "main".into()))
    }
    fn review(
        &self,
        _: &Ctx,
        _: &str,
        _: bool,
        body: &mut dyn FnMut() -> Result<Value, CoreError>,
    ) -> Result<Value, CoreError> {
        body()
    }
}

#[test]
fn only_a_retry_verdict_on_a_runs_task_starts_from_the_run_branch() {
    crate::workflow_step_ops::install_run_review(std::sync::Arc::new(MarkedRun));
    for (note, executor) in [(Some("once more"), None), (None, Some("codex"))] {
        let task = Stopped::new(json!({}));
        std::fs::write(task.ctx.pacer_home.join("run"), "").unwrap();
        task.cleaned_while_a_retry_waits(true);
        let cancel = crate::task_review_native::Cancellation::default();
        let (retry, _) =
            native::retry_with_feedback(&task.ctx, MISSING, None, executor, note, &cancel).unwrap();
        let retry = task.linked(&retry);
        if note.is_some() {
            task.continues_the_work(&retry);
            continue;
        }
        assert!(retry["worktree"].is_null(), "{retry}");
        assert!(!task.tree.exists());
        assert_eq!(retry["brief"]["base"], "main");
        assert_eq!(retry["placement"]["requested"], "new");
        assert_eq!(
            retry["placement"]["reason"],
            "run-branch retry starts from the current run branch tip"
        );
    }
}

/// A git that never answers: `HEAD` of the asker's worktree is a pipe nobody writes to.
#[test]
fn an_answer_gives_a_git_that_hangs_ten_seconds_and_frees_the_clean_lock() {
    let asked = json!({"text": "Which?"});
    let task =
        Stopped::new(json!({"state": "needs_input", "question": asked, "executor": "codex"}));
    let head = task.repo.join(format!(".git/worktrees/{MISSING}/HEAD"));
    std::fs::remove_file(&head).unwrap();
    let made = std::process::Command::new("mkfifo").arg(&head).status();
    assert!(made.unwrap().success());
    let started = std::time::Instant::now();
    let params = json!({"id": MISSING, "text": "This one"});
    let error = admit(&task.ctx, "task.answer", &params).unwrap_err();
    let took = started.elapsed().as_secs();
    assert_eq!(
        error.message,
        "cannot read the asking executor's worktree head"
    );
    assert!((9..20).contains(&took), "{took} s");
    let locks = [MISSING.to_owned()];
    assert!(pacer_cleanup::with_clean_locks(&task.ctx, &locks, || ()).is_ok());
    assert!(store_task(&task.ctx, MISSING)["retriedBy"].is_null());
    assert_eq!(tasks(&task.ctx), 1);
}

/// Runs what a test puts between a person's write being decided and saved, at every try.
pub(crate) fn before_save() {
    BEFORE_SAVE.with(|slot| {
        if let Some(hook) = slot.borrow_mut().as_mut() {
            hook();
        }
    });
}

/// Changes the task before each of the next `times` saves, as a tracker or a clean-up does.
fn changes_before_save(ctx: &Ctx, times: usize, change: fn(&mut Value)) {
    let (ctx, mut left) = (ctx.clone(), times);
    let hook = move || {
        if left > 0 {
            left -= 1;
            let mut store = TaskStore::open(&ctx.pacer_home).unwrap();
            let n = left as f64;
            let write = |t: &mut Value| {
                t["resolutionCheckedAt"] = json!(20.0 - n);
                change(t);
                Ok(())
            };
            store.update_current(MISSING, 9.0, write).unwrap();
        }
    };
    BEFORE_SAVE.with(|slot| *slot.borrow_mut() = Some(Box::new(hook)));
}

/// A task that waits for an answer, with a session to continue unless `session` is false.
fn asking(session: bool) -> Stopped {
    let mut patch = json!({"state": "needs_input", "question": {"text": "which?", "at": 4.0},
        "attempts": [{"executor": "codex", "startedAt": 2.0, "endedAt": 4.0}]});
    if session {
        patch["harnessSession"] = json!("s-1");
    }
    Stopped::new(patch)
}

fn left() -> Value {
    json!({"id": MISSING, "text": "left"})
}

#[test]
fn an_answer_that_names_no_revision_outlives_another_write() {
    // Continued on its session.
    let task = asking(true);
    changes_before_save(&task.ctx, 2, |_| {});
    native(&task.ctx, "task.answer", left());
    let queued = store_task(&task.ctx, MISSING);
    assert_eq!(queued["state"], "queued", "{queued}");
    assert_eq!(queued["brief"]["qa"], json!([{"q": "which?", "a": "left"}]));
    // Without a session it goes into the brief of one retry.
    let task = asking(false);
    changes_before_save(&task.ctx, 1, |_| {});
    native(&task.ctx, "task.answer", left());
    let of = store_task(&task.ctx, MISSING);
    assert_eq!(of["question"]["answer"], "left");
    let next = store_task(&task.ctx, of["retriedBy"].as_str().unwrap());
    assert_eq!(next["brief"]["qa"], json!([{"q": "which?", "a": "left"}]));
    assert_eq!(tasks(&task.ctx), 2);
}

#[test]
fn an_answer_is_refused_for_a_named_revision_another_question_and_a_task_that_never_rests() {
    type Case = (usize, fn(&mut Value), bool);
    let accepted = |t: &mut Value| t["review"] = json!({"accepted": true});
    let cases: [Case; 6] = [
        // Another person gave a verdict meanwhile.
        (1, accepted, false),
        (1, |_| {}, true),
        (
            1,
            |t| t["question"] = json!({"text": "and now?", "at": 8.0}),
            false,
        ),
        // The same words, asked again.
        (1, |t| t["question"]["at"] = json!(8.0), false),
        (1, |t| t["question"]["answer"] = json!("right"), false),
        (100, |_| {}, false),
    ];
    for session in [true, false] {
        for (n, (times, change, named)) in cases.into_iter().enumerate() {
            let task = asking(session);
            let mut params = left();
            if named {
                params["expect_rev"] = store_task(&task.ctx, MISSING)["rev"].clone();
            }
            changes_before_save(&task.ctx, times, change);
            let error = admit(&task.ctx, "task.answer", &params).unwrap_err();
            assert_eq!(error.code, Code::Conflict, "{session} {n}");
            let kept = store_task(&task.ctx, MISSING);
            assert_eq!(kept["state"], "needs_input", "{session} {n}");
            assert_ne!(kept["question"]["answer"], "left", "{session} {n}");
            assert!(kept["brief"].get("qa").is_none(), "{session} {n}");
            assert_eq!(tasks(&task.ctx), 1, "{session} {n}");
        }
    }
}

#[test]
fn a_retry_that_names_no_revision_outlives_another_write() {
    let task = Stopped::new(json!({}));
    changes_before_save(&task.ctx, 1, |_| {});
    let reply = native(&task.ctx, "task.retry", json!({"id": MISSING}));
    task.continues_the_work(&task.linked(&reply["retry"]));
    assert_eq!(tasks(&task.ctx), 2);

    let task = Stopped::new(json!({}));
    changes_before_save(&task.ctx, 1, |_| {});
    let rev = store_task(&task.ctx, MISSING)["rev"].clone();
    let named = json!({"id": MISSING, "expect_rev": rev});
    let error = admit(&task.ctx, "task.retry", &named).unwrap_err();
    assert_eq!(error.code, Code::Conflict);
    assert_eq!(tasks(&task.ctx), 1);

    // A verdict given in between is not retried away.
    for managed_work in [false, true] {
        let task = Stopped::new(json!({}));
        let (_dir, other) = ctx_with(&[]);
        let ctx = if managed_work { &other } else { &task.ctx };
        if managed_work {
            let failed = json!({"origin": "human", "state": "failed"});
            managed(ctx, MISSING, None, failed);
        }
        changes_before_save(ctx, 1, |t| t["review"] = json!({"accepted": true}));
        let error = admit(ctx, "task.retry", &json!({"id": MISSING})).unwrap_err();
        assert_eq!(error.code, Code::Conflict);
        assert_eq!(store_task(ctx, MISSING)["review"]["accepted"], true);
        assert!(store_task(ctx, MISSING)["retriedBy"].is_null());
        assert_eq!(tasks(ctx), 1);
    }

    // Managed work restarts in place, once.
    for named in [false, true] {
        let (_dir, ctx) = ctx_with(&[]);
        managed(
            &ctx,
            MISSING,
            None,
            json!({"origin": "human", "state": "failed"}),
        );
        let mut params = json!({"id": MISSING});
        if named {
            params["expect_rev"] = store_task(&ctx, MISSING)["rev"].clone();
        }
        changes_before_save(&ctx, 1, |_| {});
        let retried = admit(&ctx, "task.retry", &params);
        assert_eq!(retried.is_ok(), !named, "{retried:?}");
        let state = if named { "failed" } else { "queued" };
        assert_eq!(store_task(&ctx, MISSING)["state"], state);
        assert_eq!(tasks(&ctx), 1);
    }
}

/// The new task of a `retry` verdict runs before the verdict is saved: neither a clean-up's write nor
/// another person's verdict in between turns that into an error.
#[test]
fn a_verdict_that_retries_outlives_another_write_once_the_retry_runs() {
    for other_verdict in [false, true] {
        let task = Stopped::new(json!({}));
        let ctx = task.ctx.clone();
        let hook = move || {
            // Only once the retry exists.
            let of = store_task(&ctx, MISSING);
            if of["retriedBy"].is_null() || !of["resolutionCheckedAt"].is_null() {
                return;
            }
            let write = |t: &mut Value| {
                t["resolutionCheckedAt"] = json!(9.0);
                if other_verdict {
                    t["review"] = json!({"accepted": true, "note": "mine", "at": 9.0});
                }
                Ok(())
            };
            let mut store = TaskStore::open(&ctx.pacer_home).unwrap();
            store.update_current(MISSING, 9.0, write).unwrap();
        };
        BEFORE_SAVE.with(|slot| *slot.borrow_mut() = Some(Box::new(hook)));
        let params =
            json!({"id": MISSING, "verdict": "retry", "executor": "codex", "note": "again"});
        let reply = crate::task_review_native::review(&task.ctx, &params).unwrap();
        let of = store_task(&task.ctx, MISSING);
        assert_eq!(
            of["resolutionCheckedAt"], 9.0,
            "nothing was written in between"
        );
        let note = if other_verdict { "mine" } else { "again" };
        assert_eq!(of["review"]["note"], note, "{of}");
        assert_eq!(of["review"]["accepted"], other_verdict);
        task.linked(&reply["retry"]);
        assert_eq!(tasks(&task.ctx), 2);
    }
}
