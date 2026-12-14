#![allow(clippy::unwrap_used)]
use super::*;
use std::{collections::HashMap, process::Command};
#[test]
fn validates_title_characters_and_body_bytes() {
    for title in ["", " ", "--repo=other", "line\nbreak", "delete\u{7f}"] {
        assert!(Input::validate_text(title, "").is_err());
    }
    assert!(Input::validate_text("\u{feff}", "").is_err());
    assert!(Input::validate_text("\u{0085}", "").is_ok());
    assert!(Input::validate_text(&"x".repeat(256), &"x".repeat(60 * 1024)).is_ok());
    assert!(Input::validate_text(&"😀".repeat(129), "").is_err());
    assert!(Input::validate_text("Title", &"é".repeat(31 * 1024)).is_err());
}
#[test]
fn pr_urls_heads_and_states_are_confirmed() {
    assert!(https("http://example.invalid").is_err());
    assert!(https("ssh://example.invalid").is_err());
    assert_eq!(
        https(" HTTPS://example.invalid/pr/1 \n").unwrap(),
        "HTTPS://example.invalid/pr/1"
    );
    assert!(pr(&json!({"state":"OPEN"}), Some("https://example.invalid")).is_none());
    let p = pr(
        &json!({"state":"open","isDraft":true,"headRefOid":"not a sha"}),
        Some("https://example.invalid"),
    )
    .unwrap();
    assert_eq!(p.state, "OPEN");
    assert!(p.draft);
    assert!(p.tip.is_none());
}
#[test]
fn push_failure_prefers_remote_rejection() {
    assert_eq!(
        push_reason(
            "To remote\n ! [rejected] run -> run (non-fast-forward)\nerror: failed to push",
            "",
            1
        ),
        "[rejected] run -> run (non-fast-forward)"
    );
}
#[test]
fn publication_env_is_separate_and_ts_compatible() {
    let ctx = Ctx::with(
        "/fixture".into(),
        "/fixture/pacer".into(),
        HashMap::from([
            ("PATH".into(), "/fixture/bin".into()),
            ("GH_TOKEN".into(), "synthetic".into()),
            ("GIT_ASKPASS".into(), "fixture-askpass".into()),
            ("GIT_TERMINAL_PROMPT".into(), "1".into()),
            ("GIT_DIR".into(), "bad".into()),
            ("GIT_WORK_TREE".into(), "bad".into()),
            ("GIT_INDEX_FILE".into(), "bad".into()),
            ("GIT_CONFIG_COUNT".into(), "0".into()),
            ("SSH_AUTH_SOCK".into(), "fixture-sock".into()),
            ("GH_ENTERPRISE_TOKEN".into(), "synthetic-enterprise".into()),
            ("PACER_TOKEN_CA_BUNDLE".into(), "no".into()),
            ("UNRELATED".into(), "no".into()),
            ("LC_MESSAGES".into(), "C".into()),
        ]),
        0.0,
    );
    let mut command = Command::new("git");
    process::environment(&ctx, &mut command);
    let env = command
        .get_envs()
        .filter_map(|(k, v)| {
            v.map(|v| {
                (
                    k.to_string_lossy().into_owned(),
                    v.to_string_lossy().into_owned(),
                )
            })
        })
        .collect::<HashMap<_, _>>();
    for name in [
        "GH_TOKEN",
        "GH_ENTERPRISE_TOKEN",
        "SSH_AUTH_SOCK",
        "LC_MESSAGES",
        "GIT_CONFIG_COUNT",
        "GIT_ASKPASS",
    ] {
        assert!(env.contains_key(name), "{name}");
    }
    for name in [
        "PACER_TOKEN_CA_BUNDLE",
        "UNRELATED",
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
    ] {
        assert!(!env.contains_key(name), "{name}");
    }
    assert_eq!(env["GIT_TERMINAL_PROMPT"], "0");
    assert_eq!(env["GH_PROMPT_DISABLED"], "1");
    // Publish does not disable hooks or add --no-verify.
    assert_eq!(command.get_args().count(), 0);
}
#[test]
fn debt_requires_person_latest_approval_and_accepts_same_tip() {
    let db = Connection::open_in_memory().unwrap();
    db.execute_batch("CREATE TABLE workflow_decisions(id TEXT,run_id TEXT,step_id TEXT,attempt INTEGER,actor TEXT,kind TEXT,choice TEXT,reason TEXT,at REAL)").unwrap();
    let key = StepKey {
        run_id: "run_a".into(),
        step_id: "approve".into(),
        attempt: 1,
        branch: String::new(),
    };
    let tip = "a".repeat(40);
    hold::record(
        &db,
        &key,
        "orchestrator",
        "publish_approved",
        "yes",
        &format!("tip={tip}"),
        1.0,
    )
    .unwrap();
    assert!(hold::unpaid(&db, "run_a").unwrap().is_none());
    hold::record(
        &db,
        &key,
        "person",
        "publish_approved",
        "yes",
        &format!("tip={tip}"),
        2.0,
    )
    .unwrap();
    assert!(hold::unpaid(&db, "run_a").unwrap().is_some());
    hold::record(
        &db,
        &key,
        "engine",
        "published",
        "url",
        &format!("tip={tip}"),
        1.5,
    )
    .unwrap();
    assert!(hold::unpaid(&db, "run_a").unwrap().is_none());
    hold::record(
        &db,
        &key,
        "person",
        "publish_approved",
        "yes",
        &format!("tip={}", "b".repeat(40)),
        3.0,
    )
    .unwrap();
    assert!(hold::unpaid(&db, "run_a").unwrap().is_some());
    assert_eq!(
        hold::tip(&format!(
            "approves: publish tip={}",
            tip.to_ascii_uppercase()
        )),
        Some(tip)
    );
}

#[test]
fn equal_clock_decisions_keep_insertion_order_for_approval_and_publication() {
    let db = Connection::open_in_memory().unwrap();
    db.execute_batch("CREATE TABLE workflow_decisions(id TEXT,run_id TEXT,step_id TEXT,attempt INTEGER,actor TEXT,kind TEXT,choice TEXT,reason TEXT,at REAL)").unwrap();
    for (id, tip) in [("z", 'a'), ("a", 'b')] {
        db.execute("INSERT INTO workflow_decisions VALUES (?,'run_a','approve',1,'person','publish_approved','yes',?,1)",params![id,format!("tip={}",tip.to_string().repeat(40))]).unwrap();
    }
    assert_eq!(
        hold::tip(&hold::unpaid(&db, "run_a").unwrap().unwrap().reason),
        Some("b".repeat(40))
    );
    db.execute("INSERT INTO workflow_decisions VALUES ('0','run_a','publish',1,'engine','published','url','legacy publication',1)",[]).unwrap();
    assert!(hold::unpaid(&db, "run_a").unwrap().is_none());
}

#[test]
fn draft_reason_uses_the_ts_word_boundary_rule() {
    assert!(published_draft("(draft=true)"));
    assert!(published_draft("tip=abc draft=true;"));
    assert!(!published_draft("redraft=true"));
    assert!(!published_draft("draft=trueish"));
}
