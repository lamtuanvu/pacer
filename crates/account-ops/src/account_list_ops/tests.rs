use super::*;
use std::collections::HashMap;

const ON_DISK: &str = "planner: claude-code\naccounts:\n  work: {kind: codex, home: ~/.codex-work}\nrunners:\n  claude-code: {}\n  codex#work: {}\n";
// `work` was removed and recreated as a Claude account after the forward check read ON_DISK.
const SNAPSHOT: &str = "planner: claude-code\naccounts:\n  work: {kind: claude}\n  extra: {kind: codex}\nrunners:\n  claude-code: {}\n";

fn ctx(root: &Path) -> Ctx {
    let ctx = Ctx {
        home: root.join("home"),
        pacer_home: root.join("pacer"),
        env: HashMap::new(),
        now: 1_000.0,
    };
    std::fs::create_dir_all(&ctx.pacer_home).unwrap();
    std::fs::write(ctx.pacer_home.join("strategy.yaml"), ON_DISK).unwrap();
    ctx
}

fn parts(ctx: &Ctx, names: &[&str]) -> Value {
    let path = ctx.pacer_home.join("strategy.yaml");
    let accounts: Vec<Value> = names
        .iter()
        .map(|name| json!({"name": name, "label": format!("snapshot {name}"), "signedIn": true, "usageReading": {"source": "snapshot"}, "usageState": {"scope": {"account": name}, "verdict": "OK"}, "diagnostics": {"readings": [{"source": "snapshot"}]}, "endpoint": {}}))
        .collect();
    json!({"strategy": {"path": path_text(&path), "name": "default", "text": SNAPSHOT}, "accounts": accounts})
}

fn snapshot_names(ctx: &Ctx) -> Vec<String> {
    let s = parse_strategy(SNAPSHOT, &ctx.pacer_home.join("strategy.yaml"), "default").unwrap();
    keys(s["accounts"].as_object().unwrap())
        .into_iter()
        .cloned()
        .collect()
}

#[tokio::test]
async fn rows_come_from_the_bridge_snapshot_not_a_concurrent_file_read() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = ctx(dir.path());
    let names = snapshot_names(&ctx);
    let names: Vec<&str> = names.iter().map(String::as_str).collect();
    assert!(names.contains(&"work") && names.contains(&"extra"));
    let reply = parts(&ctx, &names);
    let rows = account_list(&ctx, json!({}), Box::pin(async move { Ok(reply) }))
        .await
        .unwrap();
    let rows = rows.as_array().unwrap();
    assert_eq!(
        rows.iter()
            .map(|r| r["name"].as_str().unwrap())
            .collect::<Vec<_>>(),
        names
    );
    let work = rows.iter().find(|r| r["name"] == "work").unwrap();
    assert_eq!(work["kind"], "claude");
    assert_eq!(work["home"], Value::Null);
    assert_eq!(work["folder"], Value::Null);
    // The snapshot binds `claude-code` to the recreated account; the file still has `codex#work`.
    assert_eq!(work["runners"], json!(["claude-code"]));
    assert_eq!(work["locked"], "Planner — can't remove");
    assert_eq!(work["label"], "snapshot work");
    assert_eq!(work["usageReading"], json!({"source": "snapshot"}));
    // The record and the raw readings pass through untouched.
    assert_eq!(
        work["usageState"],
        json!({"scope": {"account": "work"}, "verdict": "OK"})
    );
    assert_eq!(
        work["diagnostics"],
        json!({"readings": [{"source": "snapshot"}]})
    );
}

#[tokio::test]
async fn parts_that_do_not_cover_the_snapshot_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = ctx(dir.path());
    // Parts read against the on-disk accounts cannot describe the snapshot's accounts.
    let reply = parts(&ctx, &["work"]);
    let error = account_list(&ctx, json!({}), Box::pin(async move { Ok(reply) }))
        .await
        .unwrap_err();
    assert_eq!(error.code, Code::Unavailable);
    assert_eq!(error.message, "invalid account list bridge response");
    let mut reply = parts(&ctx, &["work", "extra", "claude"]);
    reply["strategy"] = json!({"path": "x"});
    let error = account_list(&ctx, json!({}), Box::pin(async move { Ok(reply) }))
        .await
        .unwrap_err();
    assert_eq!(error.message, "invalid account list bridge response");
}

#[test]
fn shq_quotes_like_typescript() {
    assert_eq!(shq("/home/me/.codex"), "/home/me/.codex");
    assert_eq!(shq("/home/me/team's home"), "'/home/me/team'\\''s home'");
    assert_eq!(shq(""), "''");
}

#[test]
fn signin_params_take_the_name_branch_first() {
    assert_eq!(signin_params(&json!({"name": "a"})).as_deref(), Some("a"));
    assert!(signin_params(&json!({"name": "a", "target": "tmux"})).is_some());
    assert!(signin_params(&json!({"name": "a", "target": "bad"})).is_none());
    // Zod strips the unknown key and the first union branch that parses wins.
    assert!(signin_params(&json!({"name": "a", "interactive": "init"})).is_some());
    assert!(signin_params(&json!({"name": "a", "target": "builtin"})).is_none());
    assert!(signin_params(&json!({"name": ""})).is_none());
    let id = "123e4567-e89b-42d3-a456-426614174000";
    assert!(signin_params(&json!({"name": "a", "request_id": id})).is_some());
    assert!(signin_params(&json!({"name": "a", "request_id": "nope"})).is_none());
}

#[test]
fn public_value_redacts_emails_only() {
    assert_eq!(
        public_value(json!({"a": "me@x.test", "b": ["ok", "x@y"], "c": 1})),
        json!({"a": "[redacted]", "b": ["ok", "[redacted]"], "c": 1})
    );
}

fn signin_ctx(root: &Path, accounts: &str) -> Ctx {
    let ctx = ctx(root);
    std::fs::write(
        ctx.pacer_home.join("strategy.yaml"),
        format!("planner: claude-code\naccounts:\n{accounts}runners:\n  claude-code: {{}}\n"),
    )
    .unwrap();
    ctx
}

fn shell_value(command: &str, program: &str, var: &str) -> String {
    let probe = command
        .strip_suffix(program)
        .unwrap_or_else(|| panic!("{command}"));
    let out = std::process::Command::new("sh")
        .arg("-c")
        .arg(format!("{probe}printenv {var}"))
        .output()
        .unwrap();
    String::from_utf8(out.stdout).unwrap()
}

#[test]
fn signin_refuses_an_unknown_account_and_an_endpoint_account() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = signin_ctx(
        dir.path(),
        "  ep: {kind: endpoint, base_url: \"http://127.0.0.1:9/v1\", usage: unmetered}\n  c: {kind: claude}\n",
    );
    let unknown = account_signin_plan(&ctx, &json!({"name": "nope"}))
        .err()
        .unwrap();
    assert_eq!(unknown.code, Code::InvalidInput);
    assert_eq!(unknown.message, "unknown account: nope");
    let endpoint = account_signin_plan(&ctx, &json!({"name": "ep"}))
        .err()
        .unwrap();
    assert_eq!(endpoint.code, Code::NotAllowed);
    assert_eq!(endpoint.message, "account ep has no supported login");
    let proto = account_signin_plan(&ctx, &json!({"name": "__proto__"}))
        .err()
        .unwrap();
    assert_eq!(proto.code, Code::InvalidInput);
}

#[test]
fn signin_answers_the_command_for_the_default_and_a_set_folder() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = signin_ctx(
        dir.path(),
        "  c: {kind: claude}\n  x: {kind: codex}\n  w: {kind: codex, home: /srv/codex-w}\n",
    );
    let home = path_text(&ctx.home);
    let reply = |name: &str| account_signin_plan(&ctx, &json!({"name": name})).unwrap();
    let claude = reply("c");
    assert_eq!(claude.account.as_deref(), Some("c"));
    assert_eq!(
        claude.reply,
        json!({"opened": false, "target": "none", "command": format!("CLAUDE_CONFIG_DIR={home}/.claude claude")})
    );
    assert_eq!(
        reply("x").reply["command"],
        json!(format!("CODEX_HOME={home}/.codex codex login"))
    );
    assert_eq!(
        reply("w").reply["command"],
        "CODEX_HOME=/srv/codex-w codex login"
    );
}

#[test]
fn signin_quotes_hostile_folder_names_for_the_shell() {
    let dir = tempfile::tempdir().unwrap();
    for folder in [
        "/srv/with space",
        "/srv/it's",
        "/srv/dollar $HOME $(id)",
        "/srv/back`id`tick",
        "/srv/new\nline",
        "/srv/\"double\" ; rm -rf x",
        "/srv/glob*?[a]",
        "/srv/back\\slash",
    ] {
        let quoted = serde_json::to_string(folder).unwrap();
        for (kind, program, var) in [
            ("claude", "claude", "CLAUDE_CONFIG_DIR"),
            ("codex", "codex login", "CODEX_HOME"),
        ] {
            let ctx = signin_ctx(
                dir.path(),
                &format!("  c: {{kind: claude}}\n  a: {{kind: {kind}, home: {quoted}}}\n"),
            );
            let plan = account_signin_plan(&ctx, &json!({"name": "a"})).unwrap();
            let command = plan.reply["command"].as_str().unwrap();
            assert_eq!(
                shell_value(command, program, var),
                format!("{folder}\n"),
                "{command}"
            );
        }
    }
}

#[test]
fn signin_inputs_outside_the_schema_are_not_run() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = signin_ctx(dir.path(), "  c: {kind: claude}\n");
    let bad = account_signin_plan(&ctx, &json!({"name": "c", "target": "bad"}))
        .err()
        .unwrap();
    assert_eq!(bad.code, Code::InvalidInput);
    // "builtin" is not in the published target enum; only the app's own requests use it.
    let builtin = account_signin_plan(&ctx, &json!({"name": "c", "target": "builtin"}))
        .err()
        .unwrap();
    assert_eq!(builtin.code, Code::InvalidInput);
    let orca = account_signin_plan(&ctx, &json!({"interactive": "account-add-orca"}))
        .err()
        .unwrap();
    assert_eq!(orca.code, Code::NotAllowed);
    assert_eq!(orca.message, crate::ORCA_REFUSAL);
    let bad = account_signin_plan(&ctx, &json!({"interactive": "nope"}))
        .err()
        .unwrap();
    assert_eq!(bad.code, Code::InvalidInput);
    // A stray `interactive` beside a valid name is a plain sign-in of that account.
    let stray = account_signin_plan(&ctx, &json!({"interactive": "init", "name": "c"})).unwrap();
    assert_eq!(stray.account.as_deref(), Some("c"));
    let init =
        account_signin_plan(&ctx, &json!({"interactive": "init", "worktree": "/w"})).unwrap();
    let open = init.open.unwrap();
    assert!(init.account.is_none() && open.pacer_prefix);
    assert_eq!(open.argv, ["init"]);
    assert_eq!(open.worktree.as_deref(), Some("/w"));
    let add = account_signin_plan(&ctx, &json!({"interactive": "account-add"})).unwrap();
    assert_eq!(add.open.unwrap().argv, ["account", "add"]);
    assert!(account_signin_plan(&ctx, &json!({"interactive": "init", "worktree": ""})).is_err());
    let login = account_signin_plan(&ctx, &json!({"name": "c"}))
        .unwrap()
        .open
        .unwrap();
    assert_eq!(login.argv, ["claude"]);
    assert_eq!(login.title, "Sign in to c");
    assert_eq!(login.env.keys().collect::<Vec<_>>(), ["CLAUDE_CONFIG_DIR"]);
    // Orca is not in this build: the target never opens, the reply is the command text.
    let orca_target = account_signin_plan(&ctx, &json!({"name": "c", "target": "orca"})).unwrap();
    assert!(orca_target.open.is_none());
    assert!(account_signin_plan(&ctx, &json!({"name": "c", "target": "tmux"})).is_ok());
}
